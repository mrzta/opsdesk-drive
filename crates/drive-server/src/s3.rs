//! The little of S3 that the server needs: storing, reading and deleting whole objects. Any S3 server can do
//! that, so this works with all of them.

use std::{fmt, path::Path, time::Duration};

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use futures_util::{Stream, TryStreamExt};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{header, Body, Client, Method, RequestBuilder, Response, StatusCode, Url};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio_util::io::ReaderStream;

/// Where the pieces go instead of a folder.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Settings {
    /// Such as `https://s3.eu-central-1.amazonaws.com`.
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    /// How much may be stored there, to be warned in time. S3 itself does not say how much room is left.
    pub limit_bytes: Option<u64>,
}

impl fmt::Debug for S3Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Settings")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("limit_bytes", &self.limit_bytes)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Error)]
pub enum S3Error {
    #[error("there is no such object")]
    NotFound,

    /// The S3 server is there and says no, such as to a wrong key.
    #[error("the S3 storage refused it: {0}")]
    Refused(String),

    /// Worth trying again later.
    #[error("the S3 storage cannot be reached: {0}")]
    Away(String),
}

/// Waited before each further try. The apps try again too, so this only has to bridge a hiccup.
const TRY_AGAIN_AFTER: [Duration; 3] =
    [Duration::from_millis(100), Duration::from_millis(400), Duration::from_millis(1200)];
const CONNECT_WITHIN: Duration = Duration::from_secs(4);
/// Nothing came for this long.
const STALLED: Duration = Duration::from_secs(20);
const LARGE_FILE: Duration = Duration::from_secs(60 * 60);

#[derive(Clone)]
pub(crate) struct Bucket {
    client: Client,
    /// With the name of the bucket, and a slash at the end.
    url: Url,
    settings: S3Settings,
}

impl fmt::Debug for Bucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.settings.fmt(f)
    }
}

impl Bucket {
    pub(crate) fn new(settings: S3Settings) -> Result<Self, S3Error> {
        let wrong = |why: String| S3Error::Refused(why);
        let endpoint = settings.endpoint.trim_end_matches('/');
        let url = Url::parse(&format!("{endpoint}/{}/", settings.bucket))
            .map_err(|err| wrong(format!("the address {endpoint} is not right: {err}")))?;
        Ok(Self { client: client(STALLED)?, url, settings })
    }

    pub(crate) fn name(&self) -> &str {
        &self.settings.bucket
    }

    /// Whether both are on the same S3 server, whatever the buckets are called.
    pub(crate) fn is_beside(&self, other: &Self) -> bool {
        self.url.host() == other.url.host()
    }

    pub(crate) fn limit(&self) -> Option<u64> {
        self.settings.limit_bytes
    }

    pub(crate) async fn put(&self, key: &str, data: Bytes) -> Result<(), S3Error> {
        let hash = hex(&Sha256::digest(&data));
        self.ask(Method::PUT, key, &hash, |request| request.body(data.clone())).await.map(drop)
    }

    /// A file that is too large for the memory.
    pub(crate) async fn put_file(&self, key: &str, file: &Path) -> std::io::Result<()> {
        let mut hash = Sha256::new();
        let mut parts = ReaderStream::with_capacity(tokio::fs::File::open(file).await?, 1 << 20);
        while let Some(part) = parts.try_next().await? {
            hash.update(&part);
        }
        let hash = hex(&hash.finalize());
        // The answer only comes after all of it was sent.
        let patient = Self { client: client(LARGE_FILE).map_err(std::io::Error::other)?, ..self.clone() };
        let size = std::fs::metadata(file)?.len();
        let complete = |request: RequestBuilder| {
            let contents = std::fs::File::open(file).map(tokio::fs::File::from_std).map(ReaderStream::new);
            let body = Body::wrap_stream(futures_util::stream::iter([contents]).try_flatten());
            request.header(header::CONTENT_LENGTH, size).body(body)
        };
        patient.ask(Method::PUT, key, &hash, complete).await.map(drop).map_err(std::io::Error::other)
    }

    /// From byte `from` on, with how many bytes are to come.
    pub(crate) async fn get(
        &self,
        key: &str,
        from: u64,
    ) -> Result<(u64, impl Stream<Item = std::io::Result<Bytes>> + Send + use<>), S3Error> {
        let response = self
            .ask(Method::GET, key, NOTHING, |request| match from {
                0 => request,
                from => request.header(header::RANGE, format!("bytes={from}-")),
            })
            .await?;
        if from > 0 && response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(S3Error::Refused("it cannot send a part of an object".to_string()));
        }
        let size = length(&response).ok_or_else(|| S3Error::Away("no size was sent".to_string()))?;
        Ok((size, response.bytes_stream().map_err(std::io::Error::other)))
    }

    /// All of a small object. Tries again if it breaks off.
    pub(crate) async fn read(&self, key: &str) -> Result<Bytes, S3Error> {
        let mut tries = TRY_AGAIN_AFTER.iter();
        loop {
            let response = self.ask(Method::GET, key, NOTHING, |request| request).await?;
            let size = length(&response);
            let why = match response.bytes().await {
                Ok(data) if size.is_none_or(|size| size == data.len() as u64) => return Ok(data),
                Ok(_) => "it broke off".to_string(),
                Err(err) => chain(&err),
            };
            match tries.next() {
                Some(pause) => tokio::time::sleep(*pause).await,
                None => return Err(S3Error::Away(why)),
            }
        }
    }

    pub(crate) async fn size(&self, key: &str) -> Result<Option<u64>, S3Error> {
        match self.ask(Method::HEAD, key, NOTHING, |request| request).await {
            Ok(response) => Ok(length(&response)),
            Err(S3Error::NotFound) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// The names and sizes of up to a thousand objects whose name begins with `prefix`, and how to go on.
    pub(crate) async fn list(&self, prefix: &str, after: Option<&str>) -> Result<Page, S3Error> {
        // In the order of the alphabet, as they are signed.
        let mut query = after.map(|token| format!("continuation-token={}&", encode(token))).unwrap_or_default();
        query += &format!("list-type=2&prefix={}", encode(prefix));
        let response = self.ask(Method::GET, &format!("?{query}"), NOTHING, |request| request).await?;
        let text = response.text().await.map_err(|err| S3Error::Away(chain(&err)))?;
        Page::read(&text).ok_or_else(|| S3Error::Refused("the list of what is in the bucket cannot be read".to_string()))
    }

    /// Fine if it is gone already.
    pub(crate) async fn delete(&self, key: &str) -> Result<(), S3Error> {
        match self.ask(Method::DELETE, key, NOTHING, |request| request).await {
            Ok(_) | Err(S3Error::NotFound) => Ok(()),
            Err(err) => Err(err),
        }
    }

    async fn ask(
        &self,
        method: Method,
        key: &str,
        hash: &str,
        complete: impl Fn(RequestBuilder) -> RequestBuilder,
    ) -> Result<Response, S3Error> {
        let url = self.url.join(key).map_err(|err| S3Error::Refused(err.to_string()))?;
        let mut tries = TRY_AGAIN_AFTER.iter();
        loop {
            // Signed anew each time, as a signature has a time in it.
            let signed = sign(&self.settings, &method, &url, hash, Utc::now());
            let mut request = self.client.request(method.clone(), url.clone());
            for (name, value) in signed {
                request = request.header(name, value);
            }
            let why = match complete(request).send().await {
                Ok(response) if response.status().is_success() => return Ok(response),
                Ok(response) => match refusal(&method, response).await {
                    S3Error::Away(why) => why,
                    err => return Err(err),
                },
                Err(err) => chain(&err),
            };
            match tries.next() {
                Some(pause) => tokio::time::sleep(*pause).await,
                None => return Err(S3Error::Away(why)),
            }
        }
    }
}

/// A part of what is in a bucket.
#[derive(Debug, PartialEq)]
pub(crate) struct Page {
    pub(crate) objects: Vec<(String, u64)>,
    pub(crate) next: Option<String>,
}

impl Page {
    /// The answer is XML of a very simple kind. Anything unexpected is no list at all, as something that is
    /// missing in it would look as if it was not there.
    fn read(text: &str) -> Option<Self> {
        let part = |text: &str, name: &str| {
            let (_, rest) = text.split_once(&format!("<{name}>"))?;
            Some(decode(rest.split_once(&format!("</{name}>"))?.0))
        };
        if !text.trim_end().ends_with("</ListBucketResult>") {
            return None;
        }
        let mut objects = Vec::new();
        for object in text.split("<Contents>").skip(1) {
            let (object, _) = object.split_once("</Contents>")?;
            objects.push((part(object, "Key")?, part(object, "Size")?.trim().parse().ok()?));
        }
        let next = match part(text, "IsTruncated")?.trim() {
            "true" => Some(part(text, "NextContinuationToken")?),
            "false" => None,
            _ => return None,
        };
        Some(Self { objects, next })
    }
}

fn decode(text: &str) -> String {
    let mut text = text.to_string();
    for (code, sign) in [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#34;", "\""), ("&apos;", "'"), ("&#39;", "'"), ("&amp;", "&")] {
        text = text.replace(code, sign);
    }
    text
}

/// For a query, as it has to be signed.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => char::from(byte).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn client(answer_within: Duration) -> Result<Client, S3Error> {
    Client::builder()
        .connect_timeout(CONNECT_WITHIN)
        .read_timeout(answer_within)
        // The signature is only for the address it was made for.
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .tcp_nodelay(true)
        .pool_idle_timeout(Duration::from_secs(30))
        .build()
        .map_err(|err| S3Error::Refused(chain(&err)))
}

fn length(response: &Response) -> Option<u64> {
    response.headers().get(header::CONTENT_LENGTH)?.to_str().ok()?.parse().ok()
}

async fn refusal(method: &Method, response: Response) -> S3Error {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let part = |name: &str| {
        let (_, rest) = text.split_once(&format!("<{name}>"))?;
        Some(rest.split_once("</")?.0.chars().take(200).collect::<String>())
    };
    let code = part("Code").unwrap_or_default();
    // A bucket that is not there also answers 404, which must never look like a lost object. The answer to a
    // question about the size has no text that could say which of the two it is.
    let no_object = code == "NoSuchKey" || (*method == Method::HEAD && code.is_empty());
    if status == StatusCode::NOT_FOUND && no_object {
        return S3Error::NotFound;
    }
    let why = format!("{status} {code} {}", part("Message").unwrap_or_default());
    let why = why.trim().to_string();
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS || code == "SlowDown" {
        S3Error::Away(why)
    } else {
        S3Error::Refused(why)
    }
}

/// An error with what caused it, and without the address.
fn chain(err: &reqwest::Error) -> String {
    let mut text = if err.is_timeout() { "it takes too long".to_string() } else { "no answer".to_string() };
    let mut cause = std::error::Error::source(err);
    while let Some(err) = cause {
        text = format!("{text}: {err}");
        cause = err.source();
    }
    text
}

/// The hash of nothing.
const NOTHING: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn keyed(key: &[u8], text: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key of any length will do");
    mac.update(text.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// AWS Signature Version 4. The names of objects here only have letters, digits and `/`, `-` and `.`, which
/// are signed as they are.
fn sign(
    settings: &S3Settings,
    method: &Method,
    url: &Url,
    hash: &str,
    now: DateTime<Utc>,
) -> [(&'static str, String); 3] {
    let (time, day) = (now.format("%Y%m%dT%H%M%SZ").to_string(), now.format("%Y%m%d").to_string());
    let mut host = url.host_str().unwrap_or_default().to_string();
    if let Some(port) = url.port() {
        host = format!("{host}:{port}");
    }
    const NAMES: &str = "host;x-amz-content-sha256;x-amz-date";
    let request = format!(
        "{method}\n{}\n{}\nhost:{host}\nx-amz-content-sha256:{hash}\nx-amz-date:{time}\n\n{NAMES}\n{hash}",
        url.path(),
        url.query().unwrap_or_default()
    );
    let scope = format!("{day}/{}/s3/aws4_request", settings.region);
    let text = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{}", hex(&Sha256::digest(request)));
    let mut key = format!("AWS4{}", settings.secret_key).into_bytes();
    for part in [&day, &settings.region, "s3", "aws4_request"] {
        key = keyed(&key, part);
    }
    let signature = hex(&keyed(&key, &text));
    let id = &settings.access_key;
    [
        ("x-amz-date", time),
        ("x-amz-content-sha256", hash.to_string()),
        (
            "authorization",
            format!("AWS4-HMAC-SHA256 Credential={id}/{scope}, SignedHeaders={NAMES}, Signature={signature}"),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_read_in_full_or_not_at_all() {
        let object = |key: &str, size: &str| format!("<Contents><Key>{key}</Key><Size>{size}</Size></Contents>");
        let list = |inside: &str| format!("<?xml?><ListBucketResult>{inside}</ListBucketResult>\n");
        let two = object("a/b", "3") + &object("a/&amp;c", "0");
        let page = Page::read(&list(&format!("<IsTruncated>false</IsTruncated>{two}"))).unwrap();
        assert_eq!(page.objects, [("a/b".to_string(), 3), ("a/&c".to_string(), 0)]);
        assert_eq!(page.next, None);
        let more = format!("<IsTruncated>true</IsTruncated><NextContinuationToken>a+b=</NextContinuationToken>{two}");
        assert_eq!(Page::read(&list(&more)).unwrap().next.as_deref(), Some("a+b="));
        for wrong in [
            more.clone(),
            list(&two),
            list("<IsTruncated>true</IsTruncated>"),
            list(&format!("<IsTruncated>false</IsTruncated>{}", object("a", "x"))),
            "<html>".to_string(),
        ] {
            assert_eq!(Page::read(&wrong), None, "{wrong}");
        }
        assert_eq!(encode("a+b=/c-1"), "a%2Bb%3D%2Fc-1");
    }

    #[test]
    fn signatures_are_right() {
        // The signing key of the example in the AWS documentation.
        let mut key = b"AWS4wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_vec();
        for part in ["20150830", "us-east-1", "iam", "aws4_request"] {
            key = keyed(&key, part);
        }
        assert_eq!(hex(&key), "c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9");
        assert_eq!(hex(&Sha256::digest(b"")), NOTHING);

        let settings = S3Settings {
            endpoint: String::new(),
            bucket: String::new(),
            region: "garage".to_string(),
            access_key: "id".to_string(),
            secret_key: "secret".to_string(),
            limit_bytes: None,
        };
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let signed = |url: &str| sign(&settings, &Method::GET, &Url::parse(url).unwrap(), NOTHING, now);
        let one = signed("http://s3.example.com:3900/bucket/a");
        assert_eq!(one[0].1, "20270115T080000Z");
        assert!(one[2].1.contains("Credential=id/20270115/garage/s3/aws4_request, SignedHeaders=host;"));
        assert_ne!(one[2].1, signed("http://s3.example.com:3900/bucket/a?prefix=b")[2].1, "so is the question");
        assert_ne!(one[2].1, signed("http://s3.example.com/bucket/a")[2].1, "the port is signed too");
        assert!(!format!("{settings:?}").contains("secret"), "no secrets in the log");
    }
}
