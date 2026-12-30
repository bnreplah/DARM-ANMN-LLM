//! One call to this node's own API that stops the model when it is given up.
//!
//! The API may not take a closed connection for a lost caller: HTTP lets a
//! client close its sending half and still wait for the answer. A reset is
//! unmistakable, so an abandoned call resets its connection. Otherwise a model
//! would go on working for a caller that timed out, and the next caller would
//! wait behind it.

use crate::network::openai::request_parse::MESH_TARGET_HEADER;
use anyhow::Result;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::task::JoinSet;

/// How long to let the API finish with an answered connection.
const GOODBYE: Duration = Duration::from_millis(250);

/// Dropping the returned future before it is done resets the connection.
pub(super) async fn chat(
    api_port: u16,
    target_node: Option<&str>,
    body: Vec<u8>,
) -> Result<http::Response<Bytes>> {
    let stream = TcpStream::connect(("127.0.0.1", api_port)).await?;
    stream.set_nodelay(true)?;
    stream.set_zero_linger()?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    // Owned by this future: dropping it drops the socket.
    let mut connections = JoinSet::new();
    connections.spawn(connection);

    let mut request = http::Request::post("/v1/chat/completions")
        .header(http::header::HOST, format!("127.0.0.1:{api_port}"))
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::CONNECTION, "close");
    if let Some(node) = target_node {
        request = request.header(MESH_TARGET_HEADER, node);
    }
    let request = request.body(Full::new(Bytes::from(body)))?;
    let (parts, body) = sender.send_request(request).await?.into_parts();
    let body = body.collect().await?.to_bytes();
    // The API closes first, so it does not see an answered call reset.
    drop(sender);
    let _ = tokio::time::timeout(GOODBYE, connections.join_next()).await;
    Ok(http::Response::from_parts(parts, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn read_request(peer: &mut TcpStream) -> String {
        let mut request = Vec::new();
        while !request.ends_with(b"{}") {
            assert_ne!(peer.read_buf(&mut request).await.unwrap(), 0);
        }
        String::from_utf8(request).unwrap()
    }

    #[tokio::test]
    async fn an_abandoned_call_resets_its_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let call = tokio::spawn(chat(port, None, b"{}".to_vec()));
        let (mut peer, _) = listener.accept().await.unwrap();
        read_request(&mut peer).await;
        call.abort();
        let read = tokio::time::timeout(Duration::from_secs(2), peer.read_u8()).await;
        let error = read.expect("the API must notice promptly").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ConnectionReset);
    }

    #[tokio::test]
    async fn an_answered_call_returns_the_reply_and_ends_quietly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let call = tokio::spawn(chat(port, Some("node-1"), b"{}".to_vec()));
        let (mut peer, _) = listener.accept().await.unwrap();
        let request = read_request(&mut peer).await.to_ascii_lowercase();
        assert!(request.starts_with("post /v1/chat/completions http/1.1\r\n"));
        assert!(request.contains(&format!("{MESH_TARGET_HEADER}: node-1\r\n")));
        let reply = b"HTTP/1.1 503 Busy\r\nx-mesh-served-by: a\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        peer.write_all(reply).await.unwrap();
        peer.shutdown().await.unwrap();
        let reply = call.await.unwrap().unwrap();
        assert_eq!(reply.status(), 503);
        assert_eq!(reply.headers()["x-mesh-served-by"], "a");
        assert_eq!(&reply.body()[..], b"{}");
    }
}
