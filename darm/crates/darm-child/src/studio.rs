//! The studio: one page, on loopback, to place models, set how the council
//! starts, and train it.
//!
//! Whoever holds the key can make this machine load models, so: the listener
//! is loopback only, every API call carries the key in a header (which other
//! sites cannot send), and requests for any other host name are refused
//! (which stops DNS rebinding). The browser never names a program or a path:
//! those are fixed on the command line, and models are picked from one
//! directory.

use crate::calibration;
use crate::library::{Converter, Library, Source, write_atomic};
use crate::node_api::Node;
use crate::training::{self, Example, Progress, Shared, State as Training};
use axum::extract::{Path as UrlPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use darm_council::children::{Child, Placement, Startup};
use darm_council::roster::Rank;
use darm_council::router::Checks;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::future::IntoFuture;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::task::{JoinHandle, spawn_blocking};

const CHILDREN_PORT: u16 = 8791;
const MAX_IMPORTS: usize = 200;
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
                   base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub struct Settings {
    pub dir: PathBuf,
    /// Models the browser may add.
    pub imports: PathBuf,
    pub llama_server: Option<PathBuf>,
    pub converter: Option<Converter>,
    pub node: Node,
}

#[derive(Debug, Clone, Default, Serialize)]
struct Job {
    name: String,
    running: bool,
    error: Option<String>,
}

struct Inner {
    settings: Settings,
    key: String,
    port: Mutex<u16>,
    /// Held while the child directory changes.
    edit: Arc<tokio::sync::Mutex<()>>,
    job: Mutex<Job>,
    server: Mutex<Option<tokio::process::Child>>,
    progress: Shared,
    trainer: Mutex<Option<JoinHandle<()>>>,
    calibration: calibration::Shared,
    examiner: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

type App = Arc<Inner>;

#[derive(Clone)]
pub struct Studio(App);

/// An error the page shows as it is.
struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

fn refuse(why: impl Into<String>) -> Refusal {
    Refusal(StatusCode::BAD_REQUEST, why.into())
}

fn busy(why: &str) -> Refusal {
    Refusal(StatusCode::CONFLICT, why.into())
}

type Reply = Result<Json<Value>, Refusal>;

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().expect("studio lock")
}

#[derive(Debug, Serialize)]
struct Import {
    name: String,
    /// `gguf` or `safetensors`.
    kind: &'static str,
}

/// GGUF files and model directories directly inside `dir`; links are skipped.
fn imports(dir: &Path) -> Vec<Import> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<Import> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let kind = entry.file_type().ok()?;
            if kind.is_file() && name.ends_with(".gguf") {
                Some(Import { name, kind: "gguf" })
            } else if kind.is_dir() && entry.path().join("config.json").is_file() {
                Some(Import {
                    name,
                    kind: "safetensors",
                })
            } else {
                None
            }
        })
        .take(MAX_IMPORTS)
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

impl Studio {
    pub fn new(settings: Settings) -> Result<Self, String> {
        let library = Library::open(&settings.dir)?;
        let default_imports = settings.dir.join("imports");
        if settings.imports == default_imports {
            std::fs::create_dir_all(&default_imports).map_err(|e| e.to_string())?;
        }
        let settings = Settings {
            dir: library.dir().to_path_buf(),
            ..settings
        };
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| e.to_string())?;
        Ok(Self(Arc::new(Inner {
            settings,
            key: hex::encode(key),
            port: Mutex::new(0),
            edit: Arc::default(),
            job: Mutex::default(),
            server: Mutex::new(None),
            progress: Shared::default(),
            trainer: Mutex::new(None),
            calibration: calibration::Shared::default(),
            examiner: Mutex::new(None),
        })))
    }

    pub fn key(&self) -> &str {
        &self.0.key
    }

    pub fn router(&self) -> Router {
        let api = Router::new()
            .route("/state", get(state))
            .route("/fabric", put(arrange))
            .route("/children", post(add_child))
            .route("/children/{name}", delete(remove_child))
            .route("/serving", post(set_serving))
            .route("/router", delete(forget_router))
            .route(
                "/calibration",
                post(start_calibration).delete(stop_calibration),
            )
            .route("/examples", get(examples))
            .route("/training", post(start_training).delete(stop_training))
            .layer(axum::middleware::from_fn_with_state(
                Arc::clone(&self.0),
                need_key,
            ));
        let page = |kind: &'static str, body: &'static str| {
            get(move || async move { ([(header::CONTENT_TYPE, kind)], body) })
        };
        Router::new()
            .route(
                "/",
                page("text/html; charset=utf-8", include_str!("../ui/index.html")),
            )
            .route(
                "/studio.js",
                page("text/javascript", include_str!("../ui/studio.js")),
            )
            .route(
                "/studio.css",
                page("text/css", include_str!("../ui/studio.css")),
            )
            .nest("/api", api)
            .layer(axum::middleware::from_fn_with_state(
                Arc::clone(&self.0),
                need_local_host,
            ))
            .with_state(Arc::clone(&self.0))
    }

    pub async fn serve(self, listener: tokio::net::TcpListener) -> Result<(), String> {
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        *locked(&self.0.port) = address.port();
        let server = axum::serve(listener, self.router()).into_future();
        // Dropping the server drops open connections; the page only polls.
        let served = tokio::select! {
            served = server => served.map_err(|e| e.to_string()),
            () = asked_to_stop() => Ok(()),
        };
        stop_children(&self.0).await;
        served
    }
}

/// Ctrl-C, or SIGTERM where there is one.
async fn asked_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn stop_children(inner: &Inner) {
    let child = locked(&inner.server).take();
    if let Some(mut child) = child {
        let _ = child.kill().await;
    }
}

/// Only names a browser on this machine would use for this server.
async fn need_local_host(State(inner): State<App>, request: Request, next: Next) -> Response {
    let port = *locked(&inner.port);
    let host = request.headers().get(header::HOST);
    let known = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !host.is_some_and(|h| known.iter().any(|k| h.as_bytes() == k.as_bytes())) {
        return Refusal(StatusCode::FORBIDDEN, "unknown host name".into()).into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, CSP),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

fn key_matches(headers: &HeaderMap, key: &str) -> bool {
    let sent = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "));
    // Comparing digests makes the time taken say nothing about the key.
    sent.is_some_and(|sent| Sha256::digest(sent) == Sha256::digest(key.as_bytes()))
}

async fn need_key(State(inner): State<App>, request: Request, next: Next) -> Response {
    if key_matches(request.headers(), &inner.key) {
        next.run(request).await
    } else {
        let why = "open the link that darm-child studio printed";
        Refusal(StatusCode::UNAUTHORIZED, why.into()).into_response()
    }
}

/// Whether the server this studio started is still running.
fn serving(inner: &Inner) -> bool {
    let mut server = locked(&inner.server);
    let running = server
        .as_mut()
        .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
    if !running {
        *server = None;
    }
    running
}

async fn state(State(inner): State<App>) -> Reply {
    let library = Library::open(&inner.settings.dir).map_err(refuse)?;
    let node = &inner.settings.node;
    let (models, council) = tokio::join!(node.models(), node.council());
    let running = council.as_ref().and_then(|c| c.get("fabric"));
    let saved = serde_json::to_value(&library.manifest).unwrap_or_default();
    Ok(Json(json!({
        "fabric": saved,
        // The node reads the fabric once, when it starts.
        "restart_needed": running.is_some_and(|r| *r != saved),
        "manifest_path": library.manifest_path(),
        "models": models,
        "council": council,
        "imports": imports(&inner.settings.imports),
        "imports_dir": inner.settings.imports,
        "can_convert": inner.settings.converter.is_some(),
        "can_serve": inner.settings.llama_server.is_some(),
        "serving": serving(&inner),
        "job": *locked(&inner.job),
        "training": *locked(&inner.progress),
        "calibration": *locked(&inner.calibration),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arrangement {
    seats: Vec<Placement>,
    council: Startup,
}

const BUSY: &str = "another change is still running";

async fn arrange(State(inner): State<App>, Json(wanted): Json<Arrangement>) -> Reply {
    let _edit = inner.edit.try_lock().map_err(|_| busy(BUSY))?;
    let mut library = Library::open(&inner.settings.dir).map_err(refuse)?;
    library
        .arrange(wanted.seats, wanted.council)
        .map_err(refuse)?;
    Ok(Json(json!({"saved": true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewChild {
    name: String,
    /// Name of an entry in the imports directory.
    import: String,
    rank: Rank,
    #[serde(default)]
    group: Vec<String>,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    chat_template: Option<String>,
    #[serde(default)]
    repeat_penalty_milli: Option<u32>,
}

async fn add_child(State(inner): State<App>, Json(new): Json<NewChild>) -> Reply {
    let edit = Arc::clone(&inner.edit)
        .try_lock_owned()
        .map_err(|_| busy(BUSY))?;
    let import = imports(&inner.settings.imports)
        .into_iter()
        .find(|i| i.name == new.import)
        .ok_or_else(|| refuse("that model is not in the imports directory"))?;
    let path = inner.settings.imports.join(&import.name);
    let source = match (import.kind, &inner.settings.converter) {
        ("gguf", _) => Source::Gguf(path),
        (_, Some(converter)) => Source::Safetensors(path, converter.clone()),
        _ => return Err(refuse("start the studio with --converter to convert")),
    };
    let child = Child {
        name: new.name.clone(),
        rank: new.rank,
        group: new.group,
        sha256: new.sha256,
        chat_template: false,
        repeat_penalty_milli: new.repeat_penalty_milli,
    };
    *locked(&inner.job) = Job {
        name: new.name,
        running: true,
        error: None,
    };
    let worker = Arc::clone(&inner);
    spawn_blocking(move || {
        let _edit = edit;
        let result = Library::open(&worker.settings.dir).and_then(|mut library| {
            library
                .add(child, &source, new.chat_template.as_deref())
                .map(|_| ())
        });
        let mut job = locked(&worker.job);
        job.running = false;
        job.error = result.err();
    });
    Ok(Json(json!({"started": true})))
}

async fn remove_child(State(inner): State<App>, UrlPath(name): UrlPath<String>) -> Reply {
    let _edit = inner.edit.try_lock().map_err(|_| busy(BUSY))?;
    let mut library = Library::open(&inner.settings.dir).map_err(refuse)?;
    library.remove(&name).map_err(refuse)?;
    Ok(Json(json!({"removed": true})))
}

async fn forget_router(State(inner): State<App>) -> Reply {
    let forgotten = inner.settings.node.router_forget().await;
    let forgotten = forgotten.ok_or_else(|| refuse("the node is not reachable"))?;
    Ok(Json(json!({"forgotten": forgotten})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exam {
    examples: Vec<Example>,
}

/// Whether training or calibration is using the models.
fn examining(inner: &Inner) -> bool {
    let busy = |task: &Mutex<Option<tokio::task::JoinHandle<()>>>| {
        locked(task).as_ref().is_some_and(|t| !t.is_finished())
    };
    busy(&inner.trainer) || busy(&inner.examiner)
}

async fn start_calibration(State(inner): State<App>, Json(exam): Json<Exam>) -> Reply {
    training::check(&exam.examples).map_err(refuse)?;
    let count = exam.examples.len();
    if !(1..=calibration::MAX_EXAMPLES).contains(&count) {
        return Err(refuse("calibration needs 1 to 100 examples"));
    }
    let node = inner.settings.node.clone();
    let mut models = node.models().await.unwrap_or_default();
    models.truncate(calibration::MAX_MODELS);
    if models.len() < 2 {
        return Err(refuse("calibration needs a node with two or more models"));
    }
    let fabric = Library::open(&inner.settings.dir)
        .map_err(refuse)?
        .manifest
        .clone();
    // Unplaced models count as tiny here: the cautious assumption.
    let ranks = {
        let fabric = fabric.clone();
        move |model: &str| fabric.place(model).map_or(Rank::Reflex, |(rank, _)| rank)
    };
    let mut checks = Checks::default();
    let saved = &fabric.council;
    checks.confidence = saved.router_confidence.unwrap_or(checks.confidence);
    checks.min_verifiers = saved
        .router_min_verifiers
        .map_or(checks.min_verifiers, |n| n as usize);
    checks.upper_only = saved.router_verifier.as_deref() == Some("upper");
    if examining(&inner) {
        return Err(busy("training or calibration is already running"));
    }
    *locked(&inner.calibration) = calibration::Progress {
        state: calibration::State::Running,
        total: count,
        ..calibration::Progress::default()
    };
    *locked(&inner.examiner) = Some(tokio::spawn(calibration::run(
        node,
        models,
        (ranks, checks),
        exam.examples,
        Arc::clone(&inner.calibration),
    )));
    Ok(Json(json!({"started": true})))
}

async fn stop_calibration(State(inner): State<App>) -> Reply {
    if let Some(task) = locked(&inner.examiner).take()
        && !task.is_finished()
    {
        task.abort();
        calibration::finish(&inner.calibration, calibration::State::Stopped, "");
    }
    Ok(Json(json!({"stopped": true})))
}

#[derive(Deserialize)]
struct Serving {
    run: bool,
}

async fn set_serving(State(inner): State<App>, Json(wanted): Json<Serving>) -> Reply {
    if !wanted.run {
        stop_children(&inner).await;
        return Ok(Json(json!({"serving": false})));
    }
    let Some(program) = inner.settings.llama_server.clone() else {
        return Err(refuse("start the studio with --llama-server"));
    };
    let _edit = inner.edit.try_lock().map_err(|_| busy(BUSY))?;
    if serving(&inner) {
        return Err(busy("the children are already being served"));
    }
    // llama-server shares its port silently, so two servers would each get
    // some of the requests.
    if tokio::net::TcpStream::connect(("127.0.0.1", CHILDREN_PORT))
        .await
        .is_ok()
    {
        return Err(busy("another program is already using port 8791"));
    }
    let dir = inner.settings.dir.clone();
    let command =
        spawn_blocking(move || Library::open(&dir)?.server(&program, CHILDREN_PORT, None))
            .await
            .map_err(|e| refuse(e.to_string()))?
            .map_err(refuse)?;
    let child = tokio::process::Command::from(command)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| refuse(format!("could not start llama-server: {e}")))?;
    *locked(&inner.server) = Some(child);
    Ok(Json(json!({"serving": true})))
}

fn examples_path(inner: &Inner) -> PathBuf {
    inner.settings.dir.join("training.json")
}

async fn examples(State(inner): State<App>) -> Reply {
    let saved = std::fs::read(examples_path(&inner)).unwrap_or_default();
    let examples: Vec<Example> = serde_json::from_slice(&saved).unwrap_or_default();
    Ok(Json(json!(examples)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lesson {
    examples: Vec<Example>,
    rounds: usize,
}

async fn start_training(State(inner): State<App>, Json(lesson): Json<Lesson>) -> Reply {
    training::check(&lesson.examples).map_err(refuse)?;
    if lesson.examples.is_empty() {
        return Err(refuse("add at least one example"));
    }
    if !(1..=training::MAX_ROUNDS).contains(&lesson.rounds) {
        return Err(refuse("rounds must be 1 to 10"));
    }
    let council = inner.settings.node.council().await;
    let mode = council.as_ref().and_then(|c| c.get("mode"));
    match mode.and_then(Value::as_str) {
        None => return Err(refuse("the node is not reachable")),
        Some("off") => return Err(refuse("the council is off on the running node")),
        _ => {}
    }
    let bytes = serde_json::to_vec_pretty(&lesson.examples).map_err(|e| refuse(e.to_string()))?;
    write_atomic(&examples_path(&inner), &bytes).map_err(refuse)?;
    if examining(&inner) {
        return Err(busy("training or calibration is already running"));
    }
    let mut trainer = locked(&inner.trainer);
    *locked(&inner.progress) = Progress {
        state: Training::Running,
        planned_rounds: lesson.rounds,
        examples: lesson.examples.len(),
        ..Progress::default()
    };
    *trainer = Some(tokio::spawn(training::run(
        inner.settings.node.clone(),
        lesson.examples,
        lesson.rounds,
        Arc::clone(&inner.progress),
    )));
    Ok(Json(json!({"started": true})))
}

async fn stop_training(State(inner): State<App>) -> Reply {
    if let Some(trainer) = locked(&inner.trainer).take()
        && !trainer.is_finished()
    {
        trainer.abort();
        training::finish(&inner.progress, Training::Stopped, "");
    }
    Ok(Json(json!({"stopped": true})))
}
