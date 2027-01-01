//! The page, and who may use it.

use std::{collections::BTreeMap, sync::{Arc, Mutex, PoisonError}, time::{Duration, Instant}};

use axum::{
    extract::{DefaultBodyLimit, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}, Engine};
use rand::{rngs::SysRng, TryRng};
use serde::Deserialize;
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tokio::sync::Notify;

use crate::{host::Host, wishes::{self, Wish}};

const HTML: &str = include_str!("../static/setup.html");
/// Where the page says who it is. Not a cookie, as the browser would also show that to everything else on this machine,
/// whatever its port.
const SESSION: &str = "x-opsdesk-setup";
/// Without letters and digits that look alike, as on a new admin login.
const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// After a wrong password. Only whoever typed it waits, so that nobody can keep the right one out. It has 80 bits,
/// which nobody finds by guessing, however many they try at once.
const PAUSE: Duration = Duration::from_millis(500);

/// Only the hashes of both are kept.
#[derive(Default)]
struct Keys {
    password: Option<blake3::Hash>,
    session: Option<blake3::Hash>,
}

pub struct Page {
    host: Host,
    facts: Mutex<BTreeMap<String, String>>,
    keys: Mutex<Keys>,
    used: Mutex<Instant>,
    finish: Notify,
}

fn lock<T>(what: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    SysRng.try_fill_bytes(&mut bytes).expect("the system has random numbers");
    bytes
}

fn new_password() -> String {
    let letters: Vec<char> = random::<16>().iter().map(|byte| char::from(LETTERS[usize::from(byte % 32)])).collect();
    letters.chunks(4).map(String::from_iter).collect::<Vec<_>>().join("-")
}

/// However somebody typed it.
fn hash_password(typed: &str) -> blake3::Hash {
    let plain: String = typed.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect();
    blake3::hash(plain.as_bytes())
}

fn is_same(one: &Option<blake3::Hash>, other: &blake3::Hash) -> bool {
    one.as_ref().is_some_and(|one| bool::from(one.as_bytes().ct_eq(other.as_bytes())))
}

struct Problem(StatusCode, String);

impl From<String> for Problem {
    fn from(text: String) -> Self {
        Self(StatusCode::UNPROCESSABLE_ENTITY, text)
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl Page {
    pub fn new(host: Host, facts: BTreeMap<String, String>) -> Arc<Self> {
        Arc::new(Self {
            host,
            facts: Mutex::new(facts),
            keys: Mutex::default(),
            used: Mutex::new(Instant::now()),
            finish: Notify::new(),
        })
    }

    /// Makes another one, which works once.
    fn change_password(&self) -> String {
        let password = new_password();
        lock(&self.keys).password = Some(hash_password(&password));
        password
    }

    pub fn show_password(&self) {
        println!("\n  Password for the page:\n\n    {}\n", self.change_password());
    }

    pub async fn finished(&self) {
        self.finish.notified().await;
    }

    /// Ends once nobody used the page for so long. Work goes on without it.
    pub async fn alone_for(&self, long: Duration) {
        loop {
            let since = lock(&self.used).elapsed();
            if since >= long {
                return;
            }
            tokio::time::sleep(long - since).await;
        }
    }

    /// The session of whoever typed the password.
    async fn sign_in(&self, typed: &str) -> Option<String> {
        let typed = hash_password(typed);
        let session = {
            let mut keys = lock(&self.keys);
            is_same(&keys.password, &typed).then(|| {
                let session = URL_SAFE_NO_PAD.encode(random::<32>());
                *keys = Keys { password: None, session: Some(blake3::hash(session.as_bytes())) };
                session
            })
        };
        if session.is_none() {
            tokio::time::sleep(PAUSE).await;
        }
        session
    }

    fn is_signed_in(&self, headers: &HeaderMap) -> bool {
        headers.get(SESSION).is_some_and(|session| is_same(&lock(&self.keys).session, &blake3::hash(session.as_bytes())))
    }
}

/// Other web pages can make a browser send something here, but not with this header.
async fn guard(State(page): State<Arc<Page>>, request: Request, next: Next) -> Response {
    if !request.headers().contains_key(SESSION) {
        return Problem(StatusCode::FORBIDDEN, "This only answers its own page.".to_string()).into_response();
    }
    if request.uri().path() != "/api/sign-in" {
        if !page.is_signed_in(request.headers()) {
            return Problem(StatusCode::UNAUTHORIZED, "Sign in first.".to_string()).into_response();
        }
        *lock(&page.used) = Instant::now();
    }
    next.run(request).await
}

async fn protect(request: Request, next: Next) -> Response {
    let mut answer = next.run(request).await;
    let headers = answer.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_FRAME_OPTIONS, "DENY"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    answer
}

async fn show() -> Response {
    let nonce = STANDARD.encode(random::<16>());
    let rules = format!(
        "default-src 'none'; style-src 'nonce-{nonce}'; script-src 'nonce-{nonce}'; connect-src 'self'; \
         form-action 'none'; base-uri 'none'; frame-ancestors 'none'"
    );
    ([(header::CONTENT_SECURITY_POLICY, rules)], Html(HTML.replace("__CSP_NONCE__", &nonce))).into_response()
}

#[derive(Deserialize)]
struct Typed {
    text: String,
}

async fn sign_in(State(page): State<Arc<Page>>, Json(typed): Json<Typed>) -> Result<Json<Value>, Problem> {
    let wrong = || Problem(StatusCode::FORBIDDEN, "This is not the password that the terminal shows. Each one works once, so take the newest.".to_string());
    let session = page.sign_in(&typed.text).await.ok_or_else(wrong)?;
    println!("  Somebody has signed in to the page. If that was not you, press Ctrl+C now.");
    println!("  Another browser or tab needs this password, which ends the one that is signed in: {}\n", page.change_password());
    Ok(Json(json!({ "session": session })))
}

/// What the machine is like now. Takes a moment.
async fn look(State(page): State<Arc<Page>>) -> Result<Json<Value>, Problem> {
    // While something is changed, the installer does not answer for what is in between.
    let work = page.host.work().await?;
    if !work.as_ref().is_some_and(|work| work.running) {
        let facts = page.host.ask(&["facts"]).await?;
        *lock(&page.facts) = facts;
    }
    Ok(Json(json!({ "facts": *lock(&page.facts), "work": work })))
}

async fn work(State(page): State<Arc<Page>>) -> Result<Json<Value>, Problem> {
    Ok(Json(json!({ "work": page.host.work().await? })))
}

async fn name(State(page): State<Arc<Page>>, Json(typed): Json<Typed>) -> Result<Json<Value>, Problem> {
    let name = wishes::name(&typed.text)?;
    let mut found = page.host.ask(&["name", &name]).await?;
    found.insert("name".to_string(), name);
    Ok(Json(json!(found)))
}

async fn folder(State(page): State<Arc<Page>>, Json(typed): Json<Typed>) -> Result<Json<Value>, Problem> {
    Ok(Json(json!(page.host.ask(&["folder", &wishes::folder(&typed.text)?]).await?)))
}

async fn start(State(page): State<Arc<Page>>, Json(wish): Json<Wish>) -> Result<StatusCode, Problem> {
    let task = wish.task()?;
    page.host.start(task.what, &task.script, &task.secrets).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn forget(State(page): State<Arc<Page>>) -> Result<StatusCode, Problem> {
    page.host.forget().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Closes the page for good. What is being done goes on.
async fn finish(State(page): State<Arc<Page>>) -> Result<StatusCode, Problem> {
    page.host.forget().await?;
    tokio::spawn(async move {
        // So that this answer still arrives.
        tokio::time::sleep(Duration::from_millis(500)).await;
        page.finish.notify_one();
    });
    Ok(StatusCode::NO_CONTENT)
}

pub fn router(page: Arc<Page>) -> Router {
    let api = Router::new()
        .route("/api/sign-in", post(sign_in))
        .route("/api/look", post(look))
        .route("/api/work", get(work).post(start).delete(forget))
        .route("/api/name", post(name))
        .route("/api/folder", post(folder))
        .route("/api/finish", post(finish))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(page.clone(), guard));
    Router::new().route("/", get(show)).merge(api).layer(middleware::from_fn(protect)).with_state(page)
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Method};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    fn page() -> Arc<Page> {
        Page::new(Host::pretend(), BTreeMap::new())
    }

    async fn ask(page: &Arc<Page>, path: &str, headers: &[(&str, &str)], body: &str) -> Response {
        let method = if path == "/" { Method::GET } else { Method::POST };
        let mut request = Request::builder().method(method).uri(path).header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        router(page.clone()).oneshot(request.body(Body::from(body.to_string())).unwrap()).await.unwrap()
    }

    const OURS: (&str, &str) = (SESSION, "none");

    #[tokio::test]
    async fn the_right_password_works_once_and_however_it_is_typed() {
        let page = page();
        let password = page.change_password();
        assert!(page.sign_in("ABCD-EFGH-JKLM-NPQR").await.is_none());
        assert!(page.sign_in("").await.is_none());
        assert!(page.sign_in(&format!(" {} ", password.to_lowercase().replace('-', " "))).await.is_some());
        assert!(page.sign_in(&password).await.is_none());
    }

    #[tokio::test]
    async fn many_wrong_ones_do_not_keep_the_right_one_out() {
        let page = page();
        let password = page.change_password();
        let wrong: Vec<_> = (0..500)
            .map(|_| {
                let page = page.clone();
                tokio::spawn(async move { page.sign_in("wrong").await })
            })
            .collect();
        tokio::task::yield_now().await;
        let started = Instant::now();
        assert!(page.sign_in(&password).await.is_some());
        assert!(started.elapsed() < PAUSE);
        for one in wrong {
            assert!(one.await.unwrap().is_none());
        }
        assert!(started.elapsed() >= PAUSE / 2, "each of them waited");
    }

    #[tokio::test]
    async fn only_the_last_one_who_signed_in_is_let_through() {
        let page = page();
        let sign_in = async |password: String| {
            let answer = ask(&page, "/api/sign-in", &[OURS], &json!({ "text": password }).to_string()).await;
            assert_eq!(answer.status(), StatusCode::OK);
            // The browser keeps nothing of it by itself, and shows it to nobody else.
            assert!(!answer.headers().contains_key(header::SET_COOKIE));
            assert_eq!(answer.headers()[header::CACHE_CONTROL], "no-store");
            let answer: Value = serde_json::from_slice(&answer.into_body().collect().await.unwrap().to_bytes()).unwrap();
            answer["session"].as_str().unwrap().to_string()
        };
        // A name that cannot be used is refused before Docker is asked, so this tells whether somebody got through.
        let may = async |session: &str| {
            let answer = ask(&page, "/api/name", &[(SESSION, session)], r#"{"text":"a b"}"#).await;
            answer.status() == StatusCode::UNPROCESSABLE_ENTITY
        };
        assert!(!may("").await);
        let first = sign_in(page.change_password()).await;
        assert!(may(&first).await);
        assert!(!may("").await);
        let second = sign_in(page.change_password()).await;
        assert!(may(&second).await);
        assert!(!may(&first).await);
    }

    #[tokio::test]
    async fn another_web_page_gets_nothing() {
        let page = page();
        let password = json!({ "text": page.change_password() }).to_string();
        assert_eq!(ask(&page, "/api/sign-in", &[], &password).await.status(), StatusCode::FORBIDDEN);
        for path in ["/api/look", "/api/work", "/api/name", "/api/folder", "/api/finish"] {
            assert_eq!(ask(&page, path, &[], "{}").await.status(), StatusCode::FORBIDDEN, "{path}");
            assert_eq!(ask(&page, path, &[OURS], "{}").await.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
    }

    #[tokio::test]
    async fn the_page_allows_only_its_own_script() {
        let answer = ask(&page(), "/", &[], "").await;
        assert_eq!(answer.headers()[header::X_FRAME_OPTIONS], "DENY");
        let rules = answer.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_string();
        let nonce = rules.split("script-src 'nonce-").nth(1).unwrap().split('\'').next().unwrap().to_string();
        let text = String::from_utf8(answer.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
        assert!(text.contains(&format!("<script nonce=\"{nonce}\">")) && !text.contains("__CSP_NONCE__"));
    }
}
