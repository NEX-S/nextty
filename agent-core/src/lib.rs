mod feedback;
pub mod files;
mod messages;
mod model;
mod profile;
mod session;
mod store;
mod tools;
mod worker;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{env, path::PathBuf};
use tokio::sync::{mpsc, oneshot};

pub use feedback::feedback_mcp;
pub use model::{EFFORTS, ModelSettings};
pub use session::{Session, ToolStatus, Update, requests_swarm};

pub const DEFAULT_AUTO_COMPACT_TOKENS: u64 = 800_000;

#[derive(Default)]
pub struct Options {
    pub root: PathBuf,
    pub profile: Option<String>,
    pub resume: Option<String>,
    pub base_url: Option<String>,
    pub key_file: Option<PathBuf>,
    pub max_retries: u8,
    pub auto_compact_tokens: Option<u64>,
    pub settings: ModelSettings,
    pub remote: Option<String>,
    pub workspace: Option<WorkspaceTools>,
}

pub struct WorkspaceTools {
    pub schemas: Vec<Value>,
    pub calls: mpsc::UnboundedSender<ToolCall>,
}

impl WorkspaceTools {
    async fn call(&self, id: &str, name: &str, args: Value) -> Result<Value> {
        let (reply, result) = oneshot::channel();
        self.calls
            .send(ToolCall {
                id: id.into(),
                name: name.into(),
                args,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("workspace tool owner disconnected"))?;
        result
            .await
            .context("workspace tool disconnected after dispatch; outcome unknown")?
    }
}

pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
    pub reply: oneshot::Sender<Result<Value>>,
}

fn xdg(variable: &str, fallback: &str) -> Result<PathBuf> {
    Ok(match env::var_os(variable).filter(|v| !v.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(fallback),
    })
}

#[tokio::main(worker_threads = 2)]
pub async fn cli(options: Options, task: String, effort: Option<String>) -> Result<()> {
    ensure!(
        !task.trim().is_empty() || options.resume.is_some(),
        "nextty agent requires a task or resume SESSION"
    );
    let (events, mut rx) = mpsc::unbounded_channel();
    let log = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            eprintln!("{event}");
        }
    });
    let result = async {
        let mut session = Session::open(options, events).await?;
        if let Some(effort) = effort {
            session.set_effort(effort).await?;
        }
        if !task.is_empty() {
            session.input(&task).await?;
        }
        let answer = tokio::select! {
            answer = session.drive() => answer?,
            sig = tokio::signal::ctrl_c() => { sig?; session.stop().await?; anyhow::bail!("Stopped. Resume session {} with a message to continue.", session.id); }
        };
        println!("{answer}");
        Ok(())
    }.await;
    log.await?;
    result
}
