//! The studio over real HTTP, without a node or a model server.

use darm_child::node_api::Node;
use darm_child::studio::{Settings, Studio};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

struct Running {
    http: Client,
    base: String,
    key: String,
    dir: tempfile::TempDir,
}

async fn start() -> Running {
    let dir = tempfile::tempdir().unwrap();
    let studio = Studio::new(Settings {
        dir: dir.path().join("children"),
        imports: dir.path().join("children/imports"),
        llama_server: None,
        converter: None,
        // Nothing listens on port 1.
        node: Node::new("http://127.0.0.1:1", "http://127.0.0.1:1").unwrap(),
    })
    .unwrap();
    let key = studio.key().to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(studio.serve(listener));
    Running {
        http: Client::builder().no_proxy().build().unwrap(),
        base,
        key,
        dir,
    }
}

impl Running {
    async fn api(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let url = format!("{}/api{path}", self.base);
        let request = self.http.request(method, url).bearer_auth(&self.key);
        let reply = request.json(&body).send().await.unwrap();
        (reply.status(), reply.json().await.unwrap_or(Value::Null))
    }
}

#[tokio::test]
async fn only_the_key_holder_on_this_host_gets_in() {
    let studio = start().await;
    let url = format!("{}/api/state", studio.base);
    let bare = studio.http.get(&url).send().await.unwrap();
    assert_eq!(bare.status(), StatusCode::UNAUTHORIZED);
    let wrong = studio.http.get(&url).bearer_auth("0".repeat(64));
    assert_eq!(
        wrong.send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let rebound = studio.http.get(&url).bearer_auth(&studio.key);
    let rebound = rebound.header("host", "evil.example").send().await.unwrap();
    assert_eq!(rebound.status(), StatusCode::FORBIDDEN);

    let page = studio.http.get(&studio.base).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let policy = page.headers()["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("default-src 'none'") && !policy.contains("unsafe"));
    assert!(!page.text().await.unwrap().contains(&studio.key));
}

#[tokio::test]
async fn a_model_is_imported_placed_and_saved() {
    let studio = start().await;
    let imports = studio.dir.path().join("children/imports");
    std::fs::write(imports.join("tiny.gguf"), b"GGUF rest").unwrap();

    let new = |import: &str| json!({"name": "tiny", "import": import, "rank": "reflex"});
    let (status, _) = studio
        .api(Method::POST, "/children", new("../../secret.gguf"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = studio
        .api(Method::POST, "/children", new("tiny.gguf"))
        .await;
    assert_eq!(status, StatusCode::OK);
    let mut state = Value::Null;
    for _ in 0..100 {
        state = studio.api(Method::GET, "/state", Value::Null).await.1;
        if state["job"]["running"] == false {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state["job"]["error"], Value::Null);
    assert_eq!(state["fabric"]["children"][0]["name"], "tiny");
    assert_eq!(state["models"], Value::Null, "the node is not running");

    let seats = json!([
        {"model": "tiny", "rank": "reflex", "group": ["math"]},
        {"model": "org/Big:Q4", "rank": "consolidator", "group": []},
    ]);
    let council = json!({"mode": "opt-in", "placed_only": true});
    let fabric = json!({"seats": seats, "council": council});
    let (status, _) = studio.api(Method::PUT, "/fabric", fabric).await;
    assert_eq!(status, StatusCode::OK);
    let bad = json!({"seats": [], "council": {"mode": "sometimes"}});
    let (status, _) = studio.api(Method::PUT, "/fabric", bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let state = studio.api(Method::GET, "/state", Value::Null).await.1;
    assert_eq!(state["fabric"]["placements"][0]["model"], "org/Big:Q4");
    assert_eq!(state["fabric"]["council"]["mode"], "opt-in");

    let lesson = json!({"examples": [{"prompt": "2+2?", "accept": ["4"]}], "rounds": 1});
    let (status, reply) = studio.api(Method::POST, "/training", lesson).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(reply["error"], "the node is not reachable");
}

#[tokio::test]
async fn router_settings_are_saved_within_their_bounds() {
    let studio = start().await;
    let save = |council: Value| json!({"seats": [], "council": council});
    let good = json!({"router": true, "router_min_verifiers": 2, "router_verifier": "upper",
        "router_ttl_hours": 24});
    let (status, _) = studio.api(Method::PUT, "/fabric", save(good)).await;
    assert_eq!(status, StatusCode::OK);
    let (_, state) = studio.api(Method::GET, "/state", Value::Null).await;
    assert_eq!(state["fabric"]["council"]["router_min_verifiers"], 2);
    for bad in [
        json!({"router_min_verifiers": 0}),
        json!({"router_ttl_hours": 100000}),
        json!({"router_verifier": "anyone"}),
    ] {
        let (status, _) = studio.api(Method::PUT, "/fabric", save(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    // No node to forget anything on.
    let (status, _) = studio.api(Method::DELETE, "/router", Value::Null).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn calibration_needs_examples_and_models_to_compare() {
    let studio = start().await;
    let example = json!({"prompt": "2+2?", "accept": ["4"]});
    for body in [json!({"examples": []}), json!({"examples": [example]})] {
        let (status, _) = studio.api(Method::POST, "/calibration", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
