//! The children's endpoint: passes each call straight to its model's server.
//!
//! llama-server's own router keeps its connection to a model open after the
//! caller has gone, so the model works an abandoned answer out to the end
//! while the next question waits. A council gives up on slow members all the
//! time. Here the model sees the caller leave, and stops.
//!
//! Like llama-server, this has no authentication: loopback only.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const MAX_BODY: usize = 64 * 1024 * 1024;
const LOOKUP: Duration = Duration::from_secs(4);
/// These describe one connection, not the message.
const PER_CONNECTION: [HeaderName; 6] = [
    header::HOST,
    header::CONNECTION,
    header::CONTENT_LENGTH,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
    header::TE,
];

#[derive(Clone)]
struct Gateway {
    http: reqwest::Client,
    /// Where llama-server's router listens.
    router: u16,
}

/// llama-server and the endpoint in front of it; both stop when dropped.
pub struct Serving {
    process: tokio::process::Child,
    gateway: JoinHandle<()>,
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.gateway.abort();
    }
}

impl Serving {
    /// Listen on `port`, and start the server `command` builds for the port
    /// it is given.
    pub async fn start(
        port: u16,
        output: fn() -> Stdio,
        command: impl FnOnce(u16) -> Result<Command, String> + Send + 'static,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|e| format!("port {port}: {e}"))?;
        let router = free_port().await?;
        let command = tokio::task::spawn_blocking(move || command(router))
            .await
            .map_err(|e| e.to_string())??;
        let process = tokio::process::Command::from(command)
            .stdin(Stdio::null())
            .stdout(output())
            .stderr(output())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("could not start llama-server: {e}"))?;
        let app = app(router)?;
        let gateway = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { process, gateway })
    }

    pub fn process(&mut self) -> &mut tokio::process::Child {
        &mut self.process
    }
}

async fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
    let address = listener.and_then(|l| l.local_addr());
    address.map(|a| a.port()).map_err(|e| e.to_string())
}

fn app(router: u16) -> Result<Router, String> {
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    Ok(Router::new()
        .fallback(forward)
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(Gateway { http, router }))
}

/// The port of `model`'s own server, from the router's list of what it runs.
fn port_of(list: &Value, model: &str) -> Option<u16> {
    let models = list.get("data")?.as_array()?;
    let entry = models.iter().find(|m| m["id"] == model)?;
    let status = entry.get("status")?;
    if status["value"] != "loaded" {
        return None;
    }
    let args = status.get("args")?.as_array()?;
    let flag = args.iter().position(|a| a == "--port")?;
    args.get(flag + 1)?.as_str()?.parse().ok()
}

impl Gateway {
    /// Straight to the model when it is running; otherwise to the router,
    /// which loads it or explains.
    async fn port(&self, body: &[u8]) -> u16 {
        let direct = async {
            let body: Value = serde_json::from_slice(body).ok()?;
            let model = body.get("model")?.as_str()?;
            let url = format!("http://127.0.0.1:{}/models", self.router);
            let list = self.http.get(url).timeout(LOOKUP).send().await.ok()?;
            port_of(&list.json().await.ok()?, model)
        };
        direct.await.unwrap_or(self.router)
    }
}

fn without_connection(mut headers: HeaderMap) -> HeaderMap {
    for name in PER_CONNECTION {
        headers.remove(name);
    }
    headers
}

async fn forward(
    State(gateway): State<Gateway>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let port = gateway.port(&body).await;
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    let request = gateway
        .http
        .request(method, format!("http://127.0.0.1:{port}{path}"))
        .headers(without_connection(headers))
        .body(body);
    // When the caller leaves, this future or the body below is dropped, and
    // the model's connection with it.
    match request.send().await {
        Ok(reply) => {
            let (parts, body) = axum::http::Response::from(reply).into_parts();
            let headers = without_connection(parts.headers);
            (parts.status, headers, Body::new(body)).into_response()
        }
        Err(_) => (StatusCode::BAD_GATEWAY, "the model server did not answer").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use axum::routing::{get, post};
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::Notify;

    async fn listen(app: Router) -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        port
    }

    /// Tells when the work it is part of is dropped.
    struct Dropped(Arc<Notify>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    /// A gateway to a router running `m`, whose answers never end.
    async fn endless(started: Arc<Notify>, stopped: Arc<Notify>) -> u16 {
        let answer = move || async move {
            let _dropped = Dropped(stopped);
            started.notify_one();
            std::future::pending::<()>().await;
        };
        let model = listen(Router::new().route("/v1/chat/completions", post(answer))).await;
        let list = json!({"data": [{"id": "m", "status": {
            "value": "loaded", "args": ["llama-server", "--port", model.to_string()]
        }}]});
        let models = move || async move { Json(list) };
        let router = listen(Router::new().route("/models", get(models))).await;
        listen(app(router).unwrap()).await
    }

    #[tokio::test]
    async fn a_model_stops_when_its_caller_leaves() {
        let (started, stopped) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let port = endless(Arc::clone(&started), Arc::clone(&stopped)).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
        let call = tokio::spawn(http.post(url).json(&json!({"model": "m"})).send());
        let soon = Duration::from_secs(10);
        tokio::time::timeout(soon, started.notified())
            .await
            .unwrap();
        call.abort();
        let stopped = tokio::time::timeout(soon, stopped.notified()).await;
        assert!(stopped.is_ok(), "the model went on without a caller");
    }

    #[tokio::test]
    async fn everything_else_goes_to_the_router_unchanged() {
        let echo = |uri: Uri, headers: HeaderMap, body: String| async move {
            let kind = headers[header::CONTENT_TYPE].to_str().unwrap().to_string();
            (StatusCode::IM_A_TEAPOT, format!("{uri} {kind} {body}"))
        };
        let router = listen(Router::new().route("/v1/x", post(echo))).await;
        let port = listen(app(router).unwrap()).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let call = http
            .post(format!("http://127.0.0.1:{port}/v1/x?a=1"))
            .json(&json!({"model": "gone"}));
        let reply = call.send().await.unwrap();
        assert_eq!(reply.status(), StatusCode::IM_A_TEAPOT);
        let text = reply.text().await.unwrap();
        assert_eq!(text, r#"/v1/x?a=1 application/json {"model":"gone"}"#);
    }

    #[test]
    fn only_a_loaded_model_has_a_port() {
        let list = |state: &str, args: Value| json!({"data": [{"id": "m", "status": {"value": state, "args": args}}]});
        let args = json!(["llama-server", "--port", "4100", "--alias", "m"]);
        assert_eq!(port_of(&list("loaded", args.clone()), "m"), Some(4100));
        assert_eq!(port_of(&list("loaded", args.clone()), "other"), None);
        assert_eq!(port_of(&list("unloaded", args), "m"), None);
        assert_eq!(port_of(&list("loaded", json!(["--port"])), "m"), None);
    }
}
