//! The child directory:
//!
//! ```text
//! children.json          manifest, read by the plugin (DARM_COUNCIL_CHILDREN)
//! models/<name>.gguf     weights, checked against the manifest before serving
//! models/<name>.jinja    chat template override, optional
//! presets.ini            generated for llama-server's router mode
//! ```

use crate::staging;
use darm_council::children::{Child, Manifest, Placement, Startup};
use darm_council::roster::Rank;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_TEMPLATE_BYTES: usize = 64 * 1024;

pub struct Library {
    dir: PathBuf,
    pub manifest: Manifest,
}

/// How to turn a safetensors directory into GGUF.
#[derive(Debug, Clone)]
pub struct Converter {
    pub python: PathBuf,
    /// llama.cpp's `convert_hf_to_gguf.py`.
    pub script: PathBuf,
    pub outtype: Outtype,
}

/// Precisions offered. Ternary types are left out on purpose: rounding an
/// ordinary model's weights to {-1, 0, 1} destroys it. 1-bit models have to
/// be trained that way and are added as ready-made GGUF files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum Outtype {
    F16,
    #[value(name = "q8_0")]
    Q8_0,
}

impl Outtype {
    fn flag(self) -> &'static str {
        match self {
            Self::F16 => "f16",
            Self::Q8_0 => "q8_0",
        }
    }
}

pub enum Source {
    Gguf(PathBuf),
    Safetensors(PathBuf, Converter),
}

fn at(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

fn sha256(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(at(path))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(at(path))?;
        if n == 0 {
            return Ok(hex::encode(hasher.finalize()));
        }
        hasher.update(&buffer[..n]);
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no parent directory")?;
    // Created with a random name and mode 0600.
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(at(dir))?;
    tmp.write_all(bytes).map_err(at(path))?;
    tmp.persist(path).map_err(|e| at(path)(e.error))?;
    Ok(())
}

impl Converter {
    fn run(&self, model_dir: &Path, out: &Path) -> Result<(), String> {
        let staging = tempfile::tempdir_in(out.parent().ok_or("no output directory")?)
            .map_err(|e| e.to_string())?;
        staging::stage(model_dir, staging.path())?;
        // A bare environment: no tokens or proxies, and no hub access.
        let status = Command::new(&self.python)
            .arg("-s")
            .arg(&self.script)
            .arg(staging.path())
            .args(["--outtype", self.outtype.flag(), "--outfile"])
            .arg(out)
            .current_dir(staging.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", staging.path())
            .env("HF_HUB_OFFLINE", "1")
            .env("TRANSFORMERS_OFFLINE", "1")
            .status()
            .map_err(|e| format!("could not start the converter: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("the converter failed ({status})"))
        }
    }
}

impl Library {
    /// Open `dir`, creating it if needed.
    pub fn open(dir: &Path) -> Result<Self, String> {
        let models = dir.join("models");
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .recursive(true)
            .create(&models)
            .map_err(at(&models))?;
        let dir = dir.canonicalize().map_err(at(dir))?;
        // The path is written into an INI file.
        if !dir
            .to_str()
            .is_some_and(|d| !d.contains(['\n', '\r', ';', '#']))
        {
            return Err("the child directory's path has unsupported characters".into());
        }
        let path = dir.join("children.json");
        let manifest = match std::fs::read(&path) {
            Ok(bytes) => Manifest::parse(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Manifest::default(),
            Err(e) => return Err(at(&path)(e)),
        };
        Ok(Self { dir, manifest })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn manifest_path(&self) -> PathBuf {
        self.dir.join("children.json")
    }

    fn model(&self, name: &str) -> PathBuf {
        self.dir.join("models").join(format!("{name}.gguf"))
    }

    fn template(&self, name: &str) -> PathBuf {
        self.dir.join("models").join(format!("{name}.jinja"))
    }

    fn save(&self) -> Result<(), String> {
        self.manifest.validate()?;
        let bytes = serde_json::to_vec_pretty(&self.manifest).map_err(|e| e.to_string())?;
        write_atomic(&self.manifest_path(), &bytes)
    }

    /// Convert or copy the model in and record it. `child.sha256` is filled
    /// in; when it is already set, the file must match it.
    pub fn add(
        &mut self,
        mut child: Child,
        source: &Source,
        template: Option<&str>,
    ) -> Result<&Child, String> {
        let expected = std::mem::take(&mut child.sha256);
        child.sha256 = "0".repeat(64);
        child.chat_template = template.is_some();
        if template.is_some_and(|t| t.len() > MAX_TEMPLATE_BYTES) {
            return Err("the chat template is too large".into());
        }
        if child.name == "default" {
            return Err("\"default\" is reserved by llama-server".into());
        }
        // Validate the name and limits before any file is written.
        let mut next = self.manifest.clone();
        next.children.push(child.clone());
        next.validate()?;

        let models = self.dir.join("models");
        let work = tempfile::tempdir_in(&models).map_err(at(&models))?;
        let incoming = work.path().join("model.gguf");
        match source {
            Source::Gguf(path) => {
                std::fs::copy(path, &incoming).map_err(at(path))?;
            }
            Source::Safetensors(dir, converter) => converter.run(dir, &incoming)?,
        }
        let mut magic = [0u8; 4];
        std::fs::File::open(&incoming)
            .and_then(|mut f| f.read_exact(&mut magic))
            .map_err(at(&incoming))?;
        if &magic != b"GGUF" {
            return Err("the model is not a GGUF file".into());
        }
        child.sha256 = sha256(&incoming)?;
        if !expected.is_empty() && !expected.eq_ignore_ascii_case(&child.sha256) {
            return Err(format!("checksum mismatch: the file is {}", child.sha256));
        }
        if let Some(text) = template {
            write_atomic(&self.template(&child.name), text.as_bytes())?;
        }
        let model = self.model(&child.name);
        std::fs::rename(&incoming, &model).map_err(at(&model))?;
        self.manifest.children.push(child);
        self.save()?;
        self.manifest
            .children
            .last()
            .ok_or("child not recorded".into())
    }

    /// Seat models and set how the council starts. Seats named after a child
    /// move that child; the others place models the mesh already serves.
    pub fn arrange(&mut self, seats: Vec<Placement>, council: Startup) -> Result<(), String> {
        let mut next = self.manifest.clone();
        next.placements.clear();
        next.council = council;
        for seat in seats {
            match next.children.iter_mut().find(|c| c.name == seat.model) {
                Some(child) => (child.rank, child.group) = (seat.rank, seat.group),
                None => next.placements.push(seat),
            }
        }
        next.validate()?;
        self.manifest = next;
        self.save()
    }

    pub fn remove(&mut self, name: &str) -> Result<(), String> {
        let before = self.manifest.children.len();
        self.manifest.children.retain(|c| c.name != name);
        if self.manifest.children.len() == before {
            return Err(format!("no child named {name:?}"));
        }
        self.save()?;
        for path in [self.model(name), self.template(name)] {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(at(&path)(e)),
                _ => {}
            }
        }
        Ok(())
    }

    /// Hash every child file against the manifest.
    pub fn verify(&self) -> Result<(), String> {
        for child in &self.manifest.children {
            if sha256(&self.model(&child.name))? != child.sha256 {
                return Err(format!(
                    "{}: the file does not match the manifest",
                    child.name
                ));
            }
        }
        Ok(())
    }

    /// Settings for llama-server's router mode: one section per child.
    ///
    /// Without a fixed number of threads the cores are divided between the
    /// children of the lower ranks, which answer at the same time. The highest
    /// rank is only consulted after them, so it has the cores to itself.
    pub fn preset(&self, threads: Option<usize>, cores: usize) -> String {
        let children = &self.manifest.children;
        let top = children.iter().map(|c| c.rank).max();
        let share = |rank: Rank| {
            let beside = |c: &&Child| (Some(c.rank) == top) == (Some(rank) == top);
            (cores / children.iter().filter(beside).count().max(1)).max(1)
        };
        // Nothing may precede the first section: llama-server would turn it
        // into a model of its own, called "default".
        let mut out = String::new();
        for child in &self.manifest.children {
            out.push_str(&format!(
                "[{}]\nmodel = {}\nthreads = {}\n",
                child.name,
                self.model(&child.name).display(),
                threads.unwrap_or_else(|| share(child.rank))
            ));
            if child.chat_template {
                let path = self.template(&child.name);
                out.push_str(&format!(
                    "jinja = true\nchat-template-file = {}\n",
                    path.display()
                ));
            }
            if let Some(p) = child.repeat_penalty_milli {
                out.push_str(&format!(
                    "repeat-penalty = {}.{:03}\n",
                    p / 1_000,
                    p % 1_000
                ));
            }
        }
        out
    }

    /// The command that serves every child from one loopback endpoint.
    pub fn server(
        &self,
        llama_server: &Path,
        port: u16,
        threads: Option<usize>,
    ) -> Result<Command, String> {
        if self.manifest.children.is_empty() {
            return Err("no children to serve".into());
        }
        self.verify()?;
        let children = self.manifest.children.len();
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let preset = self.dir.join("presets.ini");
        write_atomic(&preset, self.preset(threads, cores).as_bytes())?;
        let mut command = Command::new(llama_server);
        // Loopback only: llama-server has no authentication of its own.
        command
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["--models-max", &children.to_string()])
            .args(["-ngl", "0", "-c", "4096"])
            // By default each child keeps up to 8 GiB of past prompts in
            // memory. With several children that starves the machine: weights
            // are paged out, turns time out, and the kernel kills servers.
            // Council prompts are short, and the router has its own memory.
            .args(["--cache-ram", "0", "--ctx-checkpoints", "0"])
            // A model can only be stopped between batches. The default of 2048
            // tokens takes a large model without a GPU over a minute, long
            // after the council gave up on it.
            .args(["-b", "128", "-ub", "128"])
            .arg("--models-preset")
            .arg(&preset);
        Ok(command)
    }
}
