//! Makes a second start of the app show the first one, where GTK cannot do that by itself: a snap gets no
//! name on the desktop's bus, unless the store allows it for each app.

use std::{
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        net::{UnixListener, UnixStream},
    },
    path::Path,
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::places::Places;

const PATIENCE: Duration = Duration::from_secs(5);

/// What a second start hands over. It goes over a socket that only this person can open, as a link can
/// hold an invitation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    /// The desktop's permission to come to the front.
    pub token: Option<String>,
    pub link: Option<String>,
}

pub enum Only {
    /// This is the only one, as long as this exists.
    First(#[allow(dead_code)] fs::File),
    /// Another one is open, and has taken over what was asked for.
    HandedOver,
}

/// `later` is called from another thread for each further start.
pub fn start(places: &Places, now: &Start, later: impl Fn(Start) + Send + 'static) -> io::Result<Only> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&places.runtime)?;
    let socket = places.runtime.join("window");
    let file = fs::OpenOptions::new().create(true).append(true).mode(0o600).open(places.runtime.join("window.lock"))?;
    // The first one can be about to listen, or about to end.
    for _ in 0..50 {
        match file.try_lock() {
            Ok(()) => {
                listen(&socket, later)?;
                return Ok(Only::First(file));
            }
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
        if hand_over(&socket, now).is_ok() {
            return Ok(Only::HandedOver);
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::other("the app is open, but does not answer"))
}

fn hand_over(socket: &Path, start: &Start) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.write_all(&serde_json::to_vec(start)?)?;
    stream.shutdown(Shutdown::Write)?;
    let mut answer = [0];
    stream.read_exact(&mut answer)
}

fn listen(socket: &Path, later: impl Fn(Start) + Send + 'static) -> io::Result<()> {
    match fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    let take = move |mut stream: UnixStream| -> io::Result<()> {
        stream.set_read_timeout(Some(PATIENCE))?;
        let mut told = Vec::new();
        Read::by_ref(&mut stream).take(64 * 1024).read_to_end(&mut told)?;
        later(serde_json::from_slice(&told)?);
        stream.write_all(b"y")
    };
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = take(stream);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn a_second_start_reaches_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let of = |name: &str| dir.path().join(name);
        let places = Places { config: of("c"), data: of("d"), cache: of("e"), runtime: of("run"), home: of("h") };
        let (told, heard) = channel();
        let first = start(&places, &Start::default(), move |start| told.send(start).unwrap()).unwrap();
        assert!(matches!(first, Only::First(_)));
        let asked = Start { token: Some("t".into()), link: Some("opsdeskdrive://join?a=b".into()) };
        for _ in 0..2 {
            let second = start(&places, &asked, |_| panic!("it is not the first")).unwrap();
            assert!(matches!(second, Only::HandedOver));
            assert_eq!(heard.recv_timeout(PATIENCE).unwrap(), asked);
        }
        // Once it is closed, or was stopped the hard way, the next one is the first.
        drop(first);
        assert!(matches!(start(&places, &asked, |_| {}).unwrap(), Only::First(_)));
    }
}
