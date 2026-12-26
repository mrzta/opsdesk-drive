use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
    thread,
    time::Duration,
};

use anyhow::Result;
use reqwest::blocking::Response;

/// Windows gives up on opening a file that gets no data for 60 seconds, so this stays small enough
/// for slow connections.
const WINDOW_CHUNKS: usize = 4;
const RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(100), Duration::from_millis(200)];

/// How many chunks to hold in memory and transfer at once.
pub fn window() -> usize {
    WINDOW_CHUNKS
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
