//! What the image needs beside the server itself. It has no shell and no curl, as each program in there is one
//! more that can have a hole.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
    time::Duration,
};

use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use crate::{store, store::StoreError, BlobStore};

const MODEL_URL: &str = "https://github.com/mrzta/opsdesk-drive/releases/download/photo-model-1";
/// The SHA-256 of each of `MODEL_FILES`, as in deploy/install.sh.
const MODEL_SUMS: [(&str, &str); 5] = [
    ("pieces.bin", "a702dee4b53ac2f8544a12bf0358d3be06738896bcdeab7fa213124b54700eaf"),
    ("pictures.onnx", "c5d781a02eb5cedff35c389dd9fa1cb577372062f565f080957988167dd68ffb"),
    ("pictures.data", "2568e4bad53a7034c6b4d0e4c0bcf20f0703edf4b938a089b488a81debc8aea2"),
    ("words.onnx", "33832da5648044fb46ef1c3179cdaf918f742d960ac1c656382db6d406a18abf"),
    ("words.data", "2d408b3eb76e2d400462430ad8f9a0c19c0bf6facb92a1d4aa88aa05292c6e77"),
];
const TRIES: u32 = 5;

/// Whether the server on this machine says that it is well. For Docker, which asks every few seconds.
pub async fn is_healthy(listens_on: SocketAddr) -> bool {
    let here: &[IpAddr] = match listens_on.ip() {
        // Not every container has the address of IPv6 for itself.
        IpAddr::V6(ip) if ip.is_unspecified() => &[Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()],
        ip if ip.is_unspecified() => &[Ipv4Addr::LOCALHOST.into()],
        ip => &[ip],
    };
    let here: Vec<SocketAddr> = here.iter().map(|ip| (*ip, listens_on.port()).into()).collect();
    let ask = async {
        let mut stream = TcpStream::connect(&here[..]).await?;
        stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await?;
        let mut start = [0; 12];
        stream.read_exact(&mut start).await?;
        std::io::Result::Ok(&start == b"HTTP/1.1 200")
    };
    matches!(tokio::time::timeout(Duration::from_secs(4), ask).await, Ok(Ok(true)))
}

/// Gets the files for the photo search and puts them into the S3 storage, unless they are there.
pub async fn get_photo_model(store: &BlobStore) -> Result<bool, StoreError> {
    if store::has_photo_model(store).await? {
        return Ok(false);
    }
    let dir = std::env::temp_dir().join("photo-model");
    tokio::fs::create_dir_all(&dir).await.map_err(|err| StoreError::Refused(err.to_string()))?;
    let done = async {
        download(MODEL_URL, &MODEL_SUMS, &dir).await.map_err(StoreError::Refused)?;
        store::add_photo_model(store, &dir).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    done.map(|()| true)
}

async fn download(from: &str, files: &[(&str, &str)], dir: &Path) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|err| err.to_string())?;
    for (name, sum) in files {
        let mut tried = 1;
        while let Err(why) = download_one(&client, &format!("{from}/{name}"), sum, &dir.join(name)).await {
            if tried == TRIES {
                return Err(format!("{name} could not be downloaded: {why}"));
            }
            tokio::time::sleep(Duration::from_secs(1 << tried)).await;
            tried += 1;
        }
    }
    Ok(())
}

async fn download_one(client: &reqwest::Client, url: &str, sum: &str, to: &Path) -> Result<(), String> {
    let mut answer = client.get(url).send().await.and_then(reqwest::Response::error_for_status).map_err(|err| err.to_string())?;
    let mut file = tokio::fs::File::create(to).await.map_err(|err| err.to_string())?;
    let mut hash = Sha256::new();
    while let Some(part) = answer.chunk().await.map_err(|err| err.to_string())? {
        hash.update(&part);
        file.write_all(&part).await.map_err(|err| err.to_string())?;
    }
    file.flush().await.map_err(|err| err.to_string())?;
    let got: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    if got == sum {
        Ok(())
    } else {
        Err("it is not the file it should be".into())
    }
}

#[cfg(test)]
mod tests {
    use axum::{http::StatusCode, routing::get, Router};

    use super::*;
    use crate::photo_search::MODEL_FILES;

    async fn serve(app: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        address
    }

    #[test]
    fn every_file_of_the_model_has_its_sum() {
        assert!(MODEL_FILES.iter().all(|file| MODEL_SUMS.iter().any(|(name, _)| name == file)));
        let setup = include_str!("../../../deploy/install.sh");
        assert!(MODEL_SUMS.iter().all(|(name, sum)| setup.contains(&format!("{sum} {name}"))));
    }

    #[tokio::test]
    async fn healthy_only_if_the_server_says_so() {
        let well = serve(Router::new().route("/healthz", get(|| async { "ok" }))).await;
        let ill = serve(Router::new().route("/healthz", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))).await;
        assert!(is_healthy(well).await);
        assert!(is_healthy(SocketAddr::from(([0, 0, 0, 0], well.port()))).await);
        assert!(is_healthy(SocketAddr::from((Ipv6Addr::UNSPECIFIED, well.port()))).await);
        assert!(!is_healthy(ill).await);
        let nobody = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        assert!(!is_healthy(nobody).await);
    }

    #[tokio::test]
    async fn only_the_right_file_is_taken() {
        let site = serve(Router::new().route("/words", get(|| async { "abc" }))).await;
        let url = format!("http://{site}/words");
        let to = std::env::temp_dir().join(format!("words-{}", uuid::Uuid::new_v4()));
        let client = reqwest::Client::new();
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        download_one(&client, &url, sum, &to).await.unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"abc");
        assert!(download_one(&client, &url, &sum.replace('b', "c"), &to).await.is_err());
        assert!(download_one(&client, &format!("{url}-not-there"), sum, &to).await.is_err());
        std::fs::remove_file(to).unwrap();
    }
}
