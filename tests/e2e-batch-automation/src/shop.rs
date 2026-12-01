// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The fake shop client: signed deliveries (the Shopify example's HMAC) over TCP to the real
//! webhook listener, in plaintext or over TLS 1.3.

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine as _;
use hmac::{Hmac, Mac};
use rustls::pki_types::ServerName;
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// A client of the webhook listener.
#[derive(Clone)]
pub struct Shop {
    pub addr: SocketAddr,
    pub secret: String,
    pub connector: Option<tokio_rustls::TlsConnector>,
}

/// The answer of the listener, byte for byte.
pub struct Answer(pub Vec<u8>);

impl Answer {
    pub fn status(&self) -> u16 {
        String::from_utf8_lossy(&self.0)
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }
}

pub fn sign(secret: &str, body: &[u8]) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(body);
    base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
}

/// A signed Shopify delivery to `/hooks/<name>`.
pub fn request(name: &str, body: &str, id: &str, secret: &str, host: &str) -> Vec<u8> {
    let s = sign(secret, body.as_bytes());
    let mut out = format!(
        "POST /hooks/{name} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
         X-Shopify-Hmac-Sha256: {s}\r\nX-Shopify-Webhook-Id: {id}\r\nX-Shopify-Topic: orders/paid\r\n\
         Content-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

impl Shop {
    fn host(&self) -> &'static str {
        if self.connector.is_some() {
            "localhost"
        } else {
            "127.0.0.1"
        }
    }

    /// Sends bytes and reads the whole answer (empty when the listener closes without one).
    pub async fn send(&self, bytes: &[u8]) -> Answer {
        let tcp = TcpStream::connect(self.addr).await.unwrap();
        let mut out = Vec::new();
        if let Some(c) = &self.connector {
            let Ok(mut tls) = c
                .connect(ServerName::try_from("localhost").unwrap(), tcp)
                .await
            else {
                return Answer(out);
            };
            let _ = tls.write_all(bytes).await;
            let _ = tokio::time::timeout(Duration::from_secs(10), tls.read_to_end(&mut out)).await;
        } else {
            let mut s = tcp;
            let _ = s.write_all(bytes).await;
            let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out)).await;
        }
        Answer(out)
    }

    /// A delivery signed with this shop's secret to the connection `shop`.
    pub async fn deliver(&self, id: &str, body: &str) -> Answer {
        self.deliver_as("shop", &self.secret, id, body).await
    }

    /// A delivery to `/hooks/<name>` signed with `secret`.
    pub async fn deliver_as(&self, name: &str, secret: &str, id: &str, body: &str) -> Answer {
        self.send(&request(name, body, id, secret, self.host()))
            .await
    }
}
