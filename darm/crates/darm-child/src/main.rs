//! `darm-child`: nest models inside `darm` as council children.

use clap::{Args, Parser, Subcommand, ValueEnum};
use darm_child::gateway::Serving;
use darm_child::library::{Converter, Library, Outtype, Source};
use darm_child::node_api::Node;
use darm_child::studio::{Settings, Studio, asked_to_stop};
use darm_council::children::Child;
use darm_council::roster::Rank;
use std::io::Write;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};

#[derive(Parser)]
#[command(name = "darm-child", version, about)]
struct Cli {
    /// Child directory (default ~/.mesh-llm/darm/children).
    #[arg(long, env = "DARM_CHILDREN_DIR", global = true)]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Add a model: a GGUF file, or a safetensors directory to convert.
    Add(AddArgs),
    /// Show the tree of children.
    List,
    /// Remove a child and its files.
    Remove { name: String },
    /// Check every file against the manifest.
    Verify,
    /// Verify, then serve every child on 127.0.0.1.
    Serve {
        /// llama-server with router mode (setup-bitnet.sh builds one).
        #[arg(long, env = "DARM_LLAMA_SERVER")]
        llama_server: PathBuf,
        #[arg(long, default_value_t = 8791)]
        port: u16,
        /// Threads per child (default: the cores divided within a tier).
        #[arg(long)]
        threads: Option<usize>,
    },
    /// Open the browser interface on 127.0.0.1: place models, set how the
    /// council starts, and train it.
    Studio(StudioArgs),
}

#[derive(Args)]
struct StudioArgs {
    #[arg(long, default_value_t = 8792)]
    port: u16,
    /// The node's OpenAI API.
    #[arg(long, default_value = "http://127.0.0.1:9337")]
    node: String,
    /// The node's management console.
    #[arg(long, default_value = "http://127.0.0.1:3131")]
    console: String,
    /// Directory of models that may be added from the browser
    /// (default: `imports` in the child directory).
    #[arg(long)]
    imports: Option<PathBuf>,
    /// Lets the studio start and stop the children's server.
    #[arg(long, env = "DARM_LLAMA_SERVER")]
    llama_server: Option<PathBuf>,
    /// Lets the studio convert safetensors models.
    #[arg(long, env = "DARM_CHILD_CONVERTER")]
    converter: Option<PathBuf>,
    #[arg(long, env = "DARM_CHILD_PYTHON", default_value = "python3")]
    python: PathBuf,
}

#[derive(Clone, Copy, ValueEnum)]
enum RankArg {
    Reflex,
    Deliberative,
    Consolidator,
}

#[derive(Args)]
struct AddArgs {
    /// Model id to serve it under: lowercase letters, digits, `.`, `_`, `-`.
    name: String,
    /// A ready GGUF file (required for 1-bit models).
    #[arg(
        long,
        conflicts_with = "safetensors",
        required_unless_present = "safetensors"
    )]
    gguf: Option<PathBuf>,
    /// A model directory with safetensors weights, to convert.
    #[arg(long, requires = "converter")]
    safetensors: Option<PathBuf>,
    /// llama.cpp's convert_hf_to_gguf.py.
    #[arg(long, env = "DARM_CHILD_CONVERTER")]
    converter: Option<PathBuf>,
    /// Python with the converter's requirements installed.
    #[arg(long, env = "DARM_CHILD_PYTHON", default_value = "python3")]
    python: PathBuf,
    #[arg(long, value_enum, default_value = "q8_0")]
    outtype: Outtype,
    /// Where it nests, e.g. `code/rust`; omit for the top level.
    #[arg(long, default_value = "")]
    group: String,
    #[arg(long, value_enum, default_value = "reflex")]
    rank: RankArg,
    /// Expected SHA-256 of the resulting GGUF file.
    #[arg(long, default_value = "")]
    sha256: String,
    /// Chat template to use instead of the embedded one.
    #[arg(long)]
    chat_template: Option<PathBuf>,
    /// Repetition penalty in thousandths, e.g. 1150.
    #[arg(long)]
    repeat_penalty_milli: Option<u32>,
}

fn say(line: &str) -> Result<(), String> {
    writeln!(std::io::stdout(), "{line}").map_err(|e| e.to_string())
}

fn add(library: &mut Library, args: AddArgs) -> Result<(), String> {
    let source = match (args.gguf, args.safetensors, args.converter) {
        (Some(path), _, _) => Source::Gguf(path),
        (None, Some(dir), Some(script)) => Source::Safetensors(
            dir,
            Converter {
                python: args.python,
                script: script.canonicalize().map_err(|e| e.to_string())?,
                outtype: args.outtype,
            },
        ),
        _ => return Err("give --gguf, or --safetensors with --converter".into()),
    };
    let child = Child {
        name: args.name,
        rank: match args.rank {
            RankArg::Reflex => Rank::Reflex,
            RankArg::Deliberative => Rank::Deliberative,
            RankArg::Consolidator => Rank::Consolidator,
        },
        group: args
            .group
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        sha256: args.sha256,
        chat_template: false,
        repeat_penalty_milli: args.repeat_penalty_milli,
    };
    let template = match args.chat_template {
        Some(path) => Some(std::fs::read_to_string(&path).map_err(|e| e.to_string())?),
        None => None,
    };
    let added = library.add(child, &source, template.as_deref())?;
    say(&format!("added {} sha256={}", added.name, added.sha256))?;
    say(&format!(
        "set DARM_COUNCIL_CHILDREN={} for the node",
        library.manifest_path().display()
    ))
}

fn list(library: &Library) -> Result<(), String> {
    let mut children: Vec<&Child> = library.manifest.children.iter().collect();
    children.sort_by_key(|c| (c.group.clone(), c.name.clone()));
    for child in children {
        let place = if child.group.is_empty() {
            "darm".to_string()
        } else {
            format!("darm/{}", child.group.join("/"))
        };
        say(&format!(
            "{place}/{}  rank={:?}  sha256={}",
            child.name, child.rank, child.sha256
        ))?;
    }
    Ok(())
}

fn run(cli: Cli) -> Result<(), String> {
    let dir = match cli.dir {
        Some(dir) => dir,
        None => std::env::home_dir()
            .ok_or("no home directory; pass --dir")?
            .join(".mesh-llm/darm/children"),
    };
    let mut library = Library::open(&dir)?;
    match cli.command {
        Action::Add(args) => add(&mut library, args),
        Action::List => list(&library),
        Action::Remove { name } => library.remove(&name),
        Action::Verify => {
            library.verify()?;
            say(&format!(
                "{} children verified",
                library.manifest.children.len()
            ))
        }
        Action::Serve {
            llama_server,
            port,
            threads,
        } => serve(library, llama_server, port, threads),
        Action::Studio(args) => studio(&dir, args),
    }
}

/// Serve until asked to stop, or until llama-server stops by itself.
fn serve(
    library: Library,
    llama_server: PathBuf,
    port: u16,
    threads: Option<usize>,
) -> Result<(), String> {
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let command = move |port| library.server(&llama_server, port, threads);
        let mut serving = Serving::start(port, Stdio::inherit, command).await?;
        let process = serving.process();
        tokio::select! {
            status = process.wait() => {
                let status = status.map_err(|e| e.to_string())?;
                Err(format!("llama-server stopped ({status})"))
            }
            () = asked_to_stop() => process.kill().await.map_err(|e| e.to_string()),
        }
    })
}

fn studio(dir: &std::path::Path, args: StudioArgs) -> Result<(), String> {
    let node = Node::new(&args.node, &args.console)?;
    let converter = match args.converter {
        Some(script) => Some(Converter {
            python: args.python,
            script: script.canonicalize().map_err(|e| e.to_string())?,
            outtype: Outtype::Q8_0,
        }),
        None => None,
    };
    let studio = Studio::new(Settings {
        dir: dir.to_path_buf(),
        imports: args.imports.unwrap_or_else(|| dir.join("imports")),
        llama_server: args.llama_server,
        converter,
        node,
    })?;
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let address = std::net::SocketAddr::from(([127, 0, 0, 1], args.port));
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .map_err(|e| format!("{address}: {e}"))?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        say("Open this link; it carries the key to this studio, so keep it private:")?;
        say(&format!("http://{address}/#key={}", studio.key()))?;
        studio.serve(listener).await
    })
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "darm-child: {message}");
            ExitCode::FAILURE
        }
    }
}
