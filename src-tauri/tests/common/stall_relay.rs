//! A relay in front of a test server that stops passing on what the client sends once a
//! chosen text went by: the server never gets it, nothing answers it and nothing fails,
//! as on a stalled link (#821). Plain text only (TLS off). Included with `#[path]` by the
//! test files that use it.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use tablemax_lib::driver::ConnectParams;
use tablemax_lib::driver::tls::SslMode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::common::ssl;

/// Relays every connection to the server; once [`Staller::arm`]ed, a connection whose
/// client sends `needle` is stalled from that message on: that message and everything
/// after it are read and dropped, until the client closes (then the server's side is
/// closed too).
pub struct Staller {
    pub port: u16,
    armed: Arc<AtomicBool>,
    stalled: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Staller {
    pub async fn start(server: &ConnectParams, needle: &'static [u8]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let armed = Arc::new(AtomicBool::new(false));
        let stalled = Arc::new(AtomicUsize::new(0));
        let upstream = (server.host.clone(), server.port);
        let (on, count) = (armed.clone(), stalled.clone());
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = TcpStream::connect(upstream.clone()).await.unwrap();
                tokio::spawn(relay(client, server, needle, on.clone(), count.clone()));
            }
        });
        Self {
            port,
            armed,
            stalled,
            task,
        }
    }

    /// `server` with the relay's address, TLS off.
    pub fn params(&self, server: &ConnectParams) -> ConnectParams {
        ConnectParams {
            host: "127.0.0.1".into(),
            port: self.port,
            ssl: ssl(SslMode::Disable, None),
            ..server.clone()
        }
    }

    /// From now on, the needle stalls the connection that sends it.
    pub fn arm(&self) {
        self.armed.store(true, SeqCst);
    }

    /// Connections stalled so far.
    pub fn stalled(&self) -> usize {
        self.stalled.load(SeqCst)
    }
}

impl Drop for Staller {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn relay(
    client: TcpStream,
    server: TcpStream,
    needle: &'static [u8],
    armed: Arc<AtomicBool>,
    stalled: Arc<AtomicUsize>,
) {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = from_server.read(&mut buf).await {
            if n == 0 || to_client.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = to_client.shutdown().await;
    });
    let mut buf = vec![0u8; 64 * 1024];
    let mut stalling = false;
    while let Ok(n) = from_client.read(&mut buf).await {
        if n == 0 {
            break;
        }
        if !stalling
            && armed.load(SeqCst)
            && buf[..n].windows(needle.len()).any(|w| w == needle)
        {
            stalling = true;
            stalled.fetch_add(1, SeqCst);
        }
        if !stalling && to_server.write_all(&buf[..n]).await.is_err() {
            break;
        }
    }
    // The client went away: so does the server's connection (it ends the transaction).
    let _ = to_server.shutdown().await;
}
