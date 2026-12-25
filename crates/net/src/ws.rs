//! WebSocket client. TLS uses the same verified root set as HTTP.

use crate::{Error, Fetcher, USER_AGENT, same_site};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue, protocol::WebSocketConfig};
use url::Url;

pub enum Outgoing {
    Text(String),
    Close,
}

#[derive(Debug)]
pub enum Incoming {
    Open,
    Text(String),
    Binary(Vec<u8>),
    Error(String),
    Closed(u16),
}

impl Fetcher {
    /// Connect in a background task. Events arrive on `events`; dropping the
    /// returned sender closes the socket.
    pub fn websocket(
        &self,
        url: Url,
        page: Url,
        events: impl Fn(Incoming) + Send + 'static,
    ) -> Result<mpsc::UnboundedSender<Outgoing>, Error> {
        match url.scheme() {
            "wss" => {}
            "ws" if page.scheme() != "https" => {}
            "ws" => return Err(Error::Blocked("mixed content")),
            s => return Err(Error::UnsupportedScheme(s.to_owned())),
        }
        let mut request = url.as_str().into_client_request().map_err(|e| Error::Network(e.to_string()))?;
        let headers = request.headers_mut();
        headers.insert("user-agent", HeaderValue::from_static(USER_AGENT));
        if let Ok(o) = HeaderValue::from_str(&page.origin().ascii_serialization()) {
            headers.insert("origin", o);
        }
        // Cookies only same-site, as for other subresources.
        let mut http = url.clone();
        let _ = http.set_scheme(if url.scheme() == "wss" { "https" } else { "http" });
        if same_site(&page, &http) {
            if let Some(c) = self.cookies.header(&http).and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok()) {
                headers.insert("cookie", c);
            }
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let config = WebSocketConfig::default().max_message_size(Some(16 << 20)).max_frame_size(Some(16 << 20));
            let connect = tokio_tungstenite::connect_async_with_config(request, Some(config), true);
            let mut socket = match tokio::time::timeout(crate::TIMEOUT, connect).await {
                Ok(Ok((s, _))) => s,
                other => {
                    events(Incoming::Error(match other {
                        Ok(Err(e)) => e.to_string(),
                        _ => "timed out".into(),
                    }));
                    events(Incoming::Closed(1006));
                    return;
                }
            };
            events(Incoming::Open);
            loop {
                tokio::select! {
                    out = rx.recv() => match out {
                        Some(Outgoing::Text(t)) => {
                            if socket.send(Message::text(t)).await.is_err() { break }
                        }
                        Some(Outgoing::Close) | None => {
                            let _ = socket.close(None).await;
                            events(Incoming::Closed(1000));
                            return;
                        }
                    },
                    msg = socket.next() => match msg {
                        Some(Ok(Message::Text(t))) => events(Incoming::Text(t.to_string())),
                        Some(Ok(Message::Binary(b))) => events(Incoming::Binary(b.to_vec())),
                        Some(Ok(Message::Close(f))) => {
                            events(Incoming::Closed(f.map_or(1005, |f| f.code.into())));
                            return;
                        }
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                }
            }
            events(Incoming::Closed(1006));
        });
        Ok(tx)
    }
}
