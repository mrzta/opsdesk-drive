use gtk::gio;

/// Runs what waits for the server or the disk on another thread, so that the window never stands still.
pub async fn run<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match gio::spawn_blocking(work).await {
        Ok(done) => done,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
