use std::{
    fmt,
    io::Read,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Condvar, Mutex, PoisonError,
    },
    thread,
    time::Duration,
};

use anyhow::Result;
use reqwest::blocking::Response;

use crate::{settings::Settings, throttle::Throttle};

/// Windows gives up on opening a file that gets no data for 60 seconds, so this stays small enough
/// for slow connections.
const WINDOW_CHUNKS: usize = 4;
/// How many files or transfers to handle at once. Kept small so many small files do not open
/// hundreds of connections or hold too much memory.
const PARALLEL_FILES: usize = 4;
const RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(100), Duration::from_millis(200)];

/// How many chunks to hold in memory and transfer at once.
pub fn window() -> usize {
    WINDOW_CHUNKS
}

/// How many small files to prepare and send in one batch.
pub fn files_window() -> usize {
    PARALLEL_FILES
}

/// Caps work in one direction at a fixed number, even when several callers ask at once.
pub struct Gate {
    free: Mutex<usize>,
    ready: Condvar,
}

impl fmt::Debug for Gate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Gate")
    }
}

impl Gate {
    fn new(permits: usize) -> Self {
        Self {
            free: Mutex::new(permits),
            ready: Condvar::new(),
        }
    }

    pub fn enter(&self) -> GateGuard<'_> {
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        while *free == 0 {
            free = self.ready.wait(free).unwrap_or_else(PoisonError::into_inner);
        }
        *free -= 1;
        GateGuard { gate: self }
    }
}

/// Holds one transfer slot until dropped.
pub struct GateGuard<'a> {
    gate: &'a Gate,
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        let mut free = self.gate.free.lock().unwrap_or_else(PoisonError::into_inner);
        *free += 1;
        self.gate.ready.notify_one();
    }
}

/// The upload and download speed limits from the settings file. Both workers and on-demand
/// downloads share these, and zero means unlimited.
#[derive(Debug)]
pub struct Limits {
    upload: Throttle,
    download: Throttle,
    upload_slots: Gate,
    download_slots: Gate,
}

impl Limits {
    pub fn new(upload_bytes_per_second: u64, download_bytes_per_second: u64) -> Self {
        Self {
            upload: Throttle::new(upload_bytes_per_second),
            download: Throttle::new(download_bytes_per_second),
            upload_slots: Gate::new(PARALLEL_FILES),
            download_slots: Gate::new(PARALLEL_FILES),
        }
    }

    pub fn from_settings(settings: &Settings) -> Self {
        Self::new(
            settings.max_upload_bytes_per_second,
            settings.max_download_bytes_per_second,
        )
    }

    pub fn set_speeds(&self, upload_bytes_per_second: u64, download_bytes_per_second: u64) {
        self.upload.set_rate(upload_bytes_per_second);
        self.download.set_rate(download_bytes_per_second);
    }

    /// Wait before sending `bytes` of an upload.
    pub fn before_upload(&self, bytes: u64) {
        self.upload.acquire(bytes);
    }

    pub fn download_limited(&self) -> bool {
        self.download.rate() != 0
    }

    /// Hold one of the fixed upload transfer slots.
    pub fn upload_slot(&self) -> GateGuard<'_> {
        self.upload_slots.enter()
    }

    /// Hold one of the fixed download transfer slots.
    pub fn download_slot(&self) -> GateGuard<'_> {
        self.download_slots.enter()
    }

    /// Read a response body while releasing its bytes no faster than the download limit.
    pub fn read_download(&self, mut response: Response) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = response.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            self.download.acquire(read as u64);
            body.extend_from_slice(&buffer[..read]);
        }
        Ok(body)
    }
}

/// Runs independent work in bounded batches and returns results in input order.
pub fn map_parallel<T, R>(
    items: &[T],
    operation: &(impl Fn(&T) -> Result<R> + Sync),
) -> Result<Vec<R>>
where
    T: Sync,
    R: Send,
{
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if items.len() == 1 {
        return Ok(vec![operation(&items[0])?]);
    }

    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let results: Vec<Mutex<Option<Result<R>>>> = (0..items.len())
        .map(|_| Mutex::new(None))
        .collect();

    thread::scope(|scope| {
        let workers = items.len().min(WINDOW_CHUNKS);
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    if failed.load(Ordering::Acquire) {
                        break;
                    }
                    let index = next.fetch_add(1, Ordering::AcqRel);
                    if index >= items.len() {
                        break;
                    }
                    let outcome = operation(&items[index]);
                    if outcome.is_err() {
                        failed.store(true, Ordering::Release);
                    }
                    *results[index].lock().unwrap() = Some(outcome);
                }
            });
        }
    });

    let mut ordered = Vec::with_capacity(items.len());
    for result in results {
        match result.into_inner().unwrap() {
            Some(outcome) => ordered.push(outcome?),
            None => break,
        }
    }
    Ok(ordered)
}

/// Runs independent work in bounded batches and returns every result in input order. Unlike
/// [`map_parallel`], one failure does not stop the other items.
pub fn map_parallel_each<T, R>(
    items: &[T],
    operation: &(impl Fn(&T) -> Result<R> + Sync),
) -> Vec<Result<R>>
where
    T: Sync,
    R: Send,
{
    if items.is_empty() {
        return Vec::new();
    }
    if items.len() == 1 {
        return vec![operation(&items[0])];
    }

    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<Result<R>>>> = (0..items.len())
        .map(|_| Mutex::new(None))
        .collect();

    thread::scope(|scope| {
        let workers = items.len().min(PARALLEL_FILES);
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::AcqRel);
                if index >= items.len() {
                    break;
                }
                let outcome = operation(&items[index]);
                *results[index].lock().unwrap() = Some(outcome);
            });
        }
    });

    results
        .into_iter()
        .map(|result| {
            result
                .into_inner()
                .unwrap()
                .expect("every parallel worker finished")
        })
        .collect()
}

/// Sends a request, retrying transport failures and 5xx answers a few times.
/// A 4xx answer is returned immediately for the caller to turn into an API error.
pub fn send_with_retry(
    mut request: impl FnMut() -> anyhow::Result<Response>,
) -> anyhow::Result<Response> {
    let mut attempts = 0;
    loop {
        match request() {
            Ok(response) => {
                let status = response.status();
                if status.is_server_error() && attempts < RETRY_DELAYS.len() {
                    crate::event_log::global().log_retry(
                        crate::event_log::RetryOperation::HttpRequest,
                        crate::event_log::RetryReason::ServerError,
                        1,
                        Some(status.as_u16()),
                    );
                    let pause = RETRY_DELAYS[attempts];
                    attempts += 1;
                    thread::sleep(pause);
                    continue;
                }
                return Ok(response);
            }
            Err(error) => {
                if attempts >= RETRY_DELAYS.len() {
                    return Err(error);
                }
                let info = crate::event_log::SafeErrorInfo::from_anyhow(&error);
                let reason = match info.category {
                    crate::event_log::ErrorCategory::Timeout => {
                        crate::event_log::RetryReason::Timeout
                    }
                    crate::event_log::ErrorCategory::Offline => {
                        crate::event_log::RetryReason::Network
                    }
                    _ => crate::event_log::RetryReason::Other,
                };
                crate::event_log::global().log_retry(
                    crate::event_log::RetryOperation::HttpRequest,
                    reason,
                    1,
                    info.http_status,
                );
                let pause = RETRY_DELAYS[attempts];
                attempts += 1;
                thread::sleep(pause);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::{blocking::Client, StatusCode};
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    #[test]
    fn parallel_results_remain_in_order() {
        let input: Vec<usize> = (0..20).collect();
        let output = map_parallel(&input, &|value| Ok(*value * 2)).unwrap();
        assert_eq!(output, (0..20).map(|value| value * 2).collect::<Vec<_>>());
    }

    #[test]
    fn parallel_each_keeps_order_and_isolated_errors() {
        let input: Vec<usize> = (0..20).collect();
        let output = map_parallel_each(&input, &|value| {
            if *value % 3 == 0 {
                Err(anyhow::anyhow!("bad {value}"))
            } else {
                Ok(*value * 2)
            }
        });
        assert_eq!(output.len(), input.len());
        for (value, result) in input.into_iter().zip(output) {
            if value % 3 == 0 {
                assert_eq!(result.unwrap_err().to_string(), format!("bad {value}"));
            } else {
                assert_eq!(result.unwrap(), value * 2);
            }
        }
    }

    #[test]
    fn limits_follow_settings_and_can_change() {
        let settings = Settings {
            max_upload_bytes_per_second: 1000,
            max_download_bytes_per_second: 2000,
            ..Settings::default()
        };
        let limits = Limits::from_settings(&settings);
        assert!(limits.download_limited());
        limits.set_speeds(0, 0);
        assert!(!limits.download_limited());
    }

    #[test]
    fn four_hundred_answers_are_not_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });

        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let response =
            send_with_retry(|| Ok(client.get(format!("http://{address}/")).send()?)).unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        server.join().unwrap();
    }
}
