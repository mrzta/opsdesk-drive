//! Sets an OpsDesk Drive server up and looks after it, on a page in the browser. It runs only for as long as
//! somebody needs it:
//!
//! `docker run --rm -it --pull always --log-driver none -p 8443:8443 -v /var/run/docker.sock:/var/run/docker.sock
//! ghcr.io/mrzta/opsdesk-drive-server:setup`
//!
//! Whoever reaches Docker rules the machine. So nothing here is left running, the page is only there over HTTPS,
//! and its password is shown in the terminal where it was started, and works once.

mod host;
mod page;
mod wishes;

use std::{collections::HashMap, net::IpAddr, process::ExitCode, sync::Arc, time::Duration};

use hyper::server::conn::http1;
use hyper_util::{rt::{TokioIo, TokioTimer}, service::TowerToHyperService};
use tokio::{net::TcpListener, process::Command, time::timeout};
use tokio_rustls::{rustls::{self, crypto::aws_lc_rs, pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer}}, TlsAcceptor};

use host::Host;
use page::Page;

/// The one inside the container.
const PORT: u16 = 8443;
/// Connections that do nothing are not kept.
const PATIENCE: Duration = Duration::from_secs(10);
/// Connections that one address can have at the same time. A browser needs about six.
const AT_ONCE: usize = 64;
/// After this long without anybody, it ends by itself.
const ALONE: Duration = Duration::from_secs(2 * 60 * 60);

/// Who is connected, so that nobody can take all the room.
#[derive(Default)]
struct Visitors(HashMap<IpAddr, Arc<()>>);

impl Visitors {
    /// What a connection keeps for as long as it is there. None if there are enough from this address.
    fn let_in(&mut self, from: IpAddr) -> Option<Arc<()>> {
        self.0.retain(|_, here| Arc::strong_count(here) > 1);
        let here = self.0.entry(from).or_default();
        // One more than there are connections, which is the one in this list.
        (Arc::strong_count(here) <= AT_ONCE).then(|| here.clone())
    }
}

/// A certificate for just this time, and its fingerprint as browsers show it.
async fn certificate() -> Result<(TlsAcceptor, String), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir();
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    let made = Command::new("openssl")
        .args(["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "30"])
        .args(["-subj", "/CN=OpsDesk Drive Setup", "-addext", "basicConstraints=critical,CA:FALSE"])
        .args(["-addext", "extendedKeyUsage=serverAuth", "-addext", "subjectAltName=DNS:opsdesk-drive-setup"])
        .arg("-keyout").arg(&key).arg("-out").arg(&cert)
        .output()
        .await?;
    if !made.status.success() {
        return Err(String::from_utf8_lossy(&made.stderr).into());
    }
    let shown = Command::new("openssl").args(["x509", "-noout", "-fingerprint", "-sha256", "-in"]).arg(&cert).output().await?;
    let shown = String::from_utf8_lossy(&shown.stdout).trim().to_string();
    let fingerprint = shown.split_once('=').map(|(_, fingerprint)| fingerprint.to_string()).unwrap_or(shown);
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from_pem_file(&cert)?], PrivateKeyDer::from_pem_file(&key)?)?;
    std::fs::remove_file(key)?;
    Ok((TlsAcceptor::from(Arc::new(config)), fingerprint))
}

async fn serve(listener: TcpListener, tls: TlsAcceptor, page: Arc<Page>) {
    let app = TowerToHyperService::new(page::router(page));
    let mut visitors = Visitors::default();
    loop {
        let Ok((stream, from)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Some(here) = visitors.let_in(from.ip()) else { continue };
        let (tls, app) = (tls.clone(), app.clone());
        tokio::spawn(async move {
            let _here = here;
            if let Ok(Ok(stream)) = timeout(PATIENCE, tls.accept(stream)).await {
                let mut server = http1::Builder::new();
                server.timer(TokioTimer::new()).header_read_timeout(PATIENCE);
                let _ = server.serve_connection(TokioIo::new(stream), app).await;
            }
        });
    }
}

/// Ctrl+C, `docker stop`, or the terminal is gone.
async fn told_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let of = |kind| signal(kind).expect("signals can be heard");
        let (mut stop, mut gone) = (of(SignalKind::terminate()), of(SignalKind::hangup()));
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = stop.recv() => {}
            _ = gone.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    println!("\n  OpsDesk Drive: setup\n  --------------------\n  One moment...");
    let host = Host::find().await?;
    // Also shows right away if this is a machine on which it cannot work.
    let facts = host.ask(&["facts"]).await?;
    let (tls, fingerprint) = certificate().await?;
    let listener = TcpListener::bind(("0.0.0.0", PORT)).await?;
    host.arrive().await?;
    let fact = |name: &str| facts.get(name).map(String::as_str).unwrap_or_default();
    let own: Vec<&str> = fact("local_ips").split(' ').filter(|ip| ip.contains('.')).collect();
    println!("\n  Open this page in your browser:\n");
    let mut shown = Vec::new();
    for ip in std::iter::once(fact("public_ip")).chain(own) {
        if !ip.is_empty() && !shown.contains(&ip) {
            println!("    https://{ip}:{}", host.port);
            shown.push(ip);
        }
    }
    println!(
        "\n  The first one works from everywhere, if your provider lets port {} through. The others are for your\n  \
         own network. Your browser warns about the certificate, as it was made just now. Go on if it shows this\n  \
         SHA-256 fingerprint:\n\n    {}\n    {}",
        host.port, &fingerprint[..48.min(fingerprint.len())], &fingerprint[48.min(fingerprint.len())..],
    );
    let page = Page::new(host.clone(), facts);
    page.show_password();
    println!("  Leave this window open. To end it, press Ctrl+C, or Finish on the page.\n");

    tokio::select! {
        () = serve(listener, tls, page.clone()) => {}
        () = page.finished() => {}
        () = page.alone_for(ALONE) => println!("  Nobody was here for two hours."),
        () = told_to_stop() => {}
    }
    if let Err(err) = host.leave().await {
        println!("  Something of it may be left, see 'docker ps -a': {err}");
    }
    println!("  The page is closed. Run the same line again to come back to it.");
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("\n  {err}\n");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_address_cannot_take_all_the_room() {
        let (one, other) = (IpAddr::from([203, 0, 113, 5]), IpAddr::from([203, 0, 113, 6]));
        let mut visitors = Visitors::default();
        let mut here: Vec<_> = (0..AT_ONCE).map(|_| visitors.let_in(one).unwrap()).collect();
        assert!(visitors.let_in(one).is_none());
        assert!(visitors.let_in(other).is_some());
        here.pop();
        assert!(visitors.let_in(one).is_some());
        here.clear();
        visitors.let_in(other);
        assert_eq!(visitors.0.len(), 1, "nobody is remembered who has left");
    }
}
