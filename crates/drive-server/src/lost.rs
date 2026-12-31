//! Notices within seconds when the machine of the database is gone.
//!
//! A program that ends says so. A machine that loses its power does not, and by default a connection to it
//! waits for many minutes, and with it whoever needs an answer. SQLx has no setting for that, so this looks
//! for the connections among the open files of the server.

use std::time::Duration;

const LOOK_EVERY: Duration = Duration::from_secs(5);

/// Sets every connection to `port` so that it ends after about ten seconds without a sign of life from the
/// other machine, however long an answer takes. Goes on for new ones.
pub async fn notice_lost_connections(port: u16) {
    if !cfg!(target_os = "linux") {
        return;
    }
    loop {
        if let Err(err) = set_all(port) {
            tracing::warn!(error = %err, "a database that is gone may be noticed late");
            return;
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

#[cfg(target_os = "linux")]
fn set_all(port: u16) -> std::io::Result<()> {
    use std::{net::SocketAddr, os::fd::BorrowedFd};

    use rustix::net::{getpeername, sockopt};

    for file in std::fs::read_dir("/proc/self/fd")? {
        let Some(number) = file?.file_name().to_str().and_then(|name| name.parse().ok()) else { continue };
        // SAFETY: it is open, or was a moment ago. If it was closed since, these calls fail, and if it is
        // another connection by now, that one only notices a lost machine sooner too.
        let socket = unsafe { BorrowedFd::borrow_raw(number) };
        let peer = getpeername(socket).ok().flatten().and_then(|peer| SocketAddr::try_from(peer).ok());
        if peer.is_none_or(|peer| peer.port() != port) {
            continue;
        }
        // For one that waits for an answer, and for one that has something to send.
        let _ = sockopt::set_tcp_keepidle(socket, Duration::from_secs(4))
            .and_then(|()| sockopt::set_tcp_keepintvl(socket, Duration::from_secs(2)))
            .and_then(|()| sockopt::set_tcp_keepcnt(socket, 3))
            .and_then(|()| sockopt::set_socket_keepalive(socket, true))
            .and_then(|()| sockopt::set_tcp_user_timeout(socket, 10_000));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn set_all(_port: u16) -> std::io::Result<()> {
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::net::{TcpListener, TcpStream};

    use rustix::net::sockopt;

    use super::*;

    #[test]
    fn only_connections_to_the_database_are_set() {
        let [database, other] = [(), ()].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
        let [to_database, to_other] = [&database, &other].map(|to| TcpStream::connect(to.local_addr().unwrap()).unwrap());
        set_all(database.local_addr().unwrap().port()).unwrap();
        assert!(sockopt::socket_keepalive(&to_database).unwrap());
        assert_eq!(sockopt::tcp_user_timeout(&to_database).unwrap(), 10_000);
        assert!(!sockopt::socket_keepalive(&to_other).unwrap());
        assert_eq!(sockopt::tcp_user_timeout(&to_other).unwrap(), 0);
    }
}
