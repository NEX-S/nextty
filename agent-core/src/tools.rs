use crate::files;
use anyhow::{Context, Result, bail, ensure};
use notify::{EventKind, RecursiveMode, Watcher};
use serde_json::{Value, json};
use std::{
    io::ErrorKind,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::Stdio,
};
use tempfile::NamedTempFile;
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::mpsc,
    task::spawn_blocking,
};

const VIEW: usize = 8192;
const LOG: usize = 1024 * 1024;

pub fn schema(name: &str) -> Value {
    let string = json!({"type":"string"});
    let path = json!({"path":string});
    let (description, properties, required) = match name {
        "read" => (
            "Read UTF-8 file bytes and its content version. Optional byte offset and limit (max 32768). Missing file has base 'missing'.",
            json!({"path":string, "offset":{"type":"integer","minimum":0}, "limit":{"type":"integer","minimum":4,"maximum":32768}}),
            vec!["path"],
        ),
        "edit" => (
            "Replace an entire file with text against its observed base, or create it with base 'missing'.",
            json!({"path": string,"base": string,"text":string}),
            vec!["path", "base", "text"],
        ),
        "run" => (
            "Run a noninteractive argv in a separate local process at the session directory, with no terminal or stdin. Prefer this for self-contained commands. Use a workspace terminal when its shell state, live output, interaction or handoff matters. Set check=true only for the user's acceptance command.",
            json!({"argv":{"type":"array","minItems":1,"items":string},"check":{"type":"boolean"}}),
            vec!["argv"],
        ),
        "inspect" => (
            "Read ELF header and sections with readelf, without running the file.",
            path,
            vec!["path"],
        ),
        "monitor" => (
            "Wait for a change from the file's observed base ('missing' for an absent file). If the user set a deadline, pass the remaining seconds as timeout. Expiry blocks the task without polling or continuing.",
            json!({"path":string,"base":string,"timeout":{"type":"integer","minimum":1,"maximum":1800}}),
            vec!["path", "base"],
        ),
        _ => unreachable!("unknown built-in tool"),
    };
    json!({"type":"function","name":name,"description":description,"parameters":{
        "type":"object","properties":properties,"required":required,"additionalProperties":false}})
}

pub async fn execute(name: &str, args: &Value, root: &Path, session_dir: &Path) -> Result<Value> {
    let field = |key: &str| {
        args[key]
            .as_str()
            .with_context(|| format!("expected string: {key}"))
    };
    let path = || field("path").map(|s| root.join(s));
    match name {
        "read" => {
            let number = |key: &str, default| {
                args.get(key).map_or(Ok(default), |n| {
                    n.as_u64().with_context(|| format!("invalid {key}"))
                })
            };
            let offset = number("offset", 0)?;
            let limit = number("limit", VIEW as u64)?;
            ensure!(
                (4..=32768).contains(&limit),
                "limit must be between 4 and 32768 bytes"
            );
            let path = path()?;
            spawn_blocking(move || read(&path, offset, limit as usize)).await?
        }
        "edit" => {
            let (path, base, text) = (
                path()?,
                field("base")?.to_owned(),
                field("text")?.to_owned(),
            );
            spawn_blocking(move || {
                Ok(json!({"path":path,"base":files::replace(&path,&base,&text)?}))
            })
            .await?
        }
        "monitor" => monitor(path()?, field("base")?).await,
        "inspect" => {
            let argv = vec![
                "readelf".into(),
                "-hSW".into(),
                "--".into(),
                field("path")?.into(),
            ];
            run(&argv, root, session_dir).await
        }
        "run" => {
            run(
                &serde_json::from_value::<Vec<String>>(args["argv"].clone())?,
                root,
                session_dir,
            )
            .await
        }
        _ => bail!("unknown tool: {name}"),
    }
}

fn read(path: &Path, offset: u64, limit: usize) -> Result<Value> {
    let (base, bytes, slice) = files::observe(path, offset, limit)?;
    ensure!(offset <= bytes, "offset {offset} exceeds file size {bytes}");
    let text = match std::str::from_utf8(&slice) {
        Ok(text) => text,
        Err(e) if e.error_len().is_none() && offset + (slice.len() as u64) < bytes => {
            std::str::from_utf8(&slice[..e.valid_up_to()])?
        }
        Err(e) => return Err(e).context("not a UTF-8 text range"),
    };
    let end = offset + text.len() as u64;
    Ok(
        json!({"path":path,"base":base,"offset":offset,"end":end,"bytes":bytes,"text":text,"truncated":offset>0||end<bytes}),
    )
}

async fn monitor(path: PathBuf, base: &str) -> Result<Value> {
    let parent = path.parent().context("file has no parent directory")?;
    let (changed, mut changes) = mpsc::channel(1);
    let (failed, mut errors) = mpsc::unbounded_channel();
    let watched = path.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // Coalescing changes is intentional; read the current state, never count events.
        match event {
            Err(e) => {
                let _ = failed.send(anyhow::Error::from(e));
            }
            Ok(e)
                if e.paths
                    .iter()
                    .any(|p| Some(p.as_path()) == watched.parent())
                    && matches!(
                        e.kind,
                        EventKind::Remove(_)
                            | EventKind::Modify(notify::event::ModifyKind::Name(_))
                    ) =>
            {
                let _ = failed.send(anyhow::anyhow!("watched directory moved or removed"));
            }
            Ok(e)
                if e.need_rescan()
                    || (!matches!(e.kind, EventKind::Access(_)) && e.paths.contains(&watched)) =>
            {
                let _ = changed.try_send(());
            }
            _ => {}
        }
    })?;
    watcher.watch(parent, RecursiveMode::NonRecursive)?;
    loop {
        let file = path.clone();
        let current = spawn_blocking(move || files::snapshot(&file)).await??;
        if current != base {
            return Ok(json!({"path":path,"base":current}));
        }
        tokio::select! {
            error = errors.recv() => return Err(error.context("file watcher stopped")?),
            event = changes.recv() => event.context("file watcher stopped")?,
        }
    }
}

struct Job(Child);

impl Drop for Job {
    fn drop(&mut self) {
        // A cancelled Future cannot await. Kill the isolated job and reap its child before returning.
        if let Some(id) = self.0.id() {
            let pid = id as libc::pid_t;
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                while libc::waitpid(pid, std::ptr::null_mut(), 0) == -1
                    && std::io::Error::last_os_error().kind() == ErrorKind::Interrupted
                {
                }
            }
        }
    }
}

async fn run(argv: &[String], root: &Path, session_dir: &Path) -> Result<Value> {
    let (program, args) = argv.split_first().context("empty argv")?;
    let mut command = Command::new(program);
    command
        .args(args)
        .env_remove("LLMUX_API_KEY")
        .env_remove("LLMUX_BASE_URL")
        .current_dir(root);
    capture_command(command, session_dir).await
}

pub(crate) async fn capture_command(mut command: Command, session_dir: &Path) -> Result<Value> {
    let mut job = Job(command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .with_context(|| format!("start {}", command.as_std().get_program().to_string_lossy()))?);
    let (stdout, stderr) = tokio::try_join!(
        capture(job.0.stdout.take().unwrap(), session_dir),
        capture(job.0.stderr.take().unwrap(), session_dir)
    )?;
    let status = job.0.wait().await?;
    Ok(json!({"exit_code":status.code(),"signal":status.signal(),"stdout":stdout,"stderr":stderr}))
}

async fn capture(mut pipe: impl AsyncRead + Unpin, dir: &Path) -> Result<Value> {
    let mut data = Vec::new();
    let mut buf = [0; 8192];
    let mut total = 0;
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        total += n;
        data.extend_from_slice(&buf[..n.min(LOG - data.len())]);
    }
    let bytes = data.len();
    if total <= VIEW {
        return Ok(json!({"text":String::from_utf8_lossy(&data),"bytes":total}));
    }
    let (file, path) = NamedTempFile::new_in(dir)?.keep()?;
    let mut file = File::from_std(file);
    file.write_all(&data).await?;
    file.sync_all().await?;
    let mut diagnostics = Vec::new();
    for line in data
        .split(|b| *b == b'\n')
        .filter_map(|s| std::str::from_utf8(s).ok())
    {
        let s = line.trim_start();
        if [
            "FAIL: ", "ERROR: ", "FAILED ", "error[", "error: ", "File \"",
        ]
        .iter()
        .any(|prefix| s.starts_with(prefix))
        {
            diagnostics.push(s.chars().take(240).collect::<String>());
            if diagnostics.len() == 8 {
                break;
            }
        }
    }
    Ok(
        json!({"bytes":total,"log":path,"stored_bytes":bytes,"log_truncated":bytes<total,
        "prefix":String::from_utf8_lossy(&data[..VIEW/2]),"suffix":String::from_utf8_lossy(&data[bytes-VIEW/2..]),
        "shown_ranges":[[0,VIEW/2],[bytes-VIEW/2,bytes]],"diagnostics":diagnostics}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};
    use tempfile::tempdir;
    use tokio::time::{sleep, timeout};

    #[tokio::test]
    async fn monitor_compares_content_across_atomic_rename() -> Result<()> {
        let dir = tempdir()?;
        let target = dir.path().join("report");
        fs::write(&target, "old")?;
        let base = files::snapshot(&target)?;
        let mut wait = Box::pin(monitor(target.clone(), &base));
        assert!(timeout(Duration::from_millis(25), &mut wait).await.is_err());
        fs::write(&target, "old")?;
        assert!(timeout(Duration::from_millis(25), &mut wait).await.is_err());
        let replacement = dir.path().join("new");
        fs::write(&replacement, "done")?;
        fs::rename(replacement, &target)?;
        let changed = timeout(Duration::from_secs(2), wait).await??;
        assert_eq!(changed["base"], files::version(b"done"));
        assert_eq!(monitor(target, &base).await?, changed);
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_reaps_child_and_stops_its_writer() -> Result<()> {
        let dir = tempdir()?;
        let argv = [
            "sh",
            "-c",
            "echo $$ > pid; (while :; do echo tick >> ticks; sleep 0.02; done) & wait",
        ]
        .map(String::from);
        let mut run = Box::pin(run(&argv, dir.path(), dir.path()));
        timeout(Duration::from_secs(2), async {
            loop {
                tokio::select! {
                    _ = &mut run => panic!("fixture exited early"),
                    _ = sleep(Duration::from_millis(10)) => {}
                }
                if dir.path().join("ticks").exists() {
                    break;
                }
            }
        })
        .await?;
        let pid: libc::pid_t = fs::read_to_string(dir.path().join("pid"))?.trim().parse()?;
        drop(run);
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        let ticks = fs::read(dir.path().join("ticks"))?;
        sleep(Duration::from_millis(80)).await;
        assert_eq!(fs::read(dir.path().join("ticks"))?, ticks);
        Ok(())
    }
}
