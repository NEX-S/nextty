use crate::files;
use anyhow::{Context, Result, bail, ensure};
use notify::{EventKind, RecursiveMode, Watcher};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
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

pub(crate) const VIEW: usize = 8192;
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
            "Replace exactly one occurrence of old_text with text in a UTF-8 file. For existing files supply the observed base and a unique exact old_text, including whitespace. Only for a new file use base 'missing' and omit old_text.",
            json!({"path": string,"base": string,"old_text":string,"text":string}),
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
            let path = path()?;
            let args = args.clone();
            spawn_blocking(move || {
                Ok(json!({"path":path,"base":edit(&path, &args, 8 * 1024 * 1024)?}))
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

pub(crate) fn edit(path: &Path, args: &Value, limit: usize) -> Result<String> {
    let base = args["base"].as_str().context("edit.base required")?;
    let text = args["text"].as_str().context("edit.text required")?;
    ensure!(text.len() <= limit, "edit exceeds {limit} bytes");
    if base == "missing" {
        ensure!(
            args["old_text"].is_null(),
            "old_text requires an existing file"
        );
        return files::replace(path, base, text);
    }
    let old = args["old_text"].as_str().context(
        "Existing files require old_text. Read the current file and supply a unique exact match",
    )?;
    files::check_edit_size(path, limit)?;
    let (current, bytes, before) = files::observe(path, 0, limit)?;
    ensure!(
        current == base,
        "file changed since read: {}",
        path.display()
    );
    ensure!(
        bytes <= limit as u64,
        "file exceeds {limit} byte edit limit"
    );
    let parts = files::replacement(std::str::from_utf8(&before)?, old, text)?;
    ensure!(
        before.len() - old.len() + text.len() <= limit,
        "edit exceeds {limit} bytes"
    );
    files::replace(path, base, &parts.concat())
}

fn read(path: &Path, offset: u64, limit: usize) -> Result<Value> {
    let (base, bytes, slice) = files::observe(path, offset, limit)?;
    excerpt(path, &base, bytes, offset, &slice)
}

pub(crate) fn excerpt(
    path: &Path,
    base: &str,
    bytes: u64,
    offset: u64,
    slice: &[u8],
) -> Result<Value> {
    ensure!(offset <= bytes, "offset {offset} exceeds file size {bytes}");
    let text = match std::str::from_utf8(slice) {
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
    let mut tail = VecDeque::<u8>::new();
    let mut buf = [0; 8192];
    let mut total = 0;
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        total += n;
        let keep = n.min(LOG - data.len());
        data.extend_from_slice(&buf[..keep]);
        if keep < n {
            // The bounded log keeps the beginning; the preview still needs the actual end.
            if tail.is_empty() {
                tail.extend(&data[LOG - VIEW / 2..]);
            }
            tail.extend(&buf[keep..n]);
            tail.drain(..tail.len() - VIEW / 2);
        }
    }
    let bytes = data.len();
    if total <= VIEW {
        return Ok(json!({"text":String::from_utf8_lossy(&data),"bytes":total}));
    }
    let suffix = if tail.is_empty() {
        &data[bytes - VIEW / 2..]
    } else {
        tail.make_contiguous()
    };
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
        "prefix":String::from_utf8_lossy(&data[..VIEW/2]),"suffix":String::from_utf8_lossy(suffix),
        "shown_ranges":[[0,VIEW/2],[total-suffix.len(),total]],"diagnostics":diagnostics}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};
    use tempfile::tempdir;
    use tokio::time::{sleep, timeout};

    #[test]
    fn a_fragment_cannot_replace_the_whole_file() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("tests.py");
        let original = "前文\n    assert n == 8\n    assert mode == 'aaa'\n";
        fs::write(&path, original)?;
        let mut args =
            json!({"base":files::version(original.as_bytes()),"text":"    assert n == 9"});
        assert!(edit(&path, &args, VIEW).is_err());
        for old in ["absent", "aa", "assert", ""] {
            args["old_text"] = json!(old);
            assert!(edit(&path, &args, VIEW).is_err());
        }
        assert_eq!(fs::read_to_string(&path)?, original);
        args["old_text"] = json!("    assert n == 8");
        edit(&path, &args, VIEW)?;
        assert_eq!(fs::read_to_string(&path)?, original.replace('8', "9"));
        args["old_text"] = json!("    assert n == 9");
        args["text"] = json!("newer");
        assert!(edit(&path, &args, VIEW).is_err());
        assert_eq!(fs::read_to_string(&path)?, original.replace('8', "9"));
        Ok(())
    }

    #[test]
    fn oversized_edit_rejects_before_hashing() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("large.bin");
        let file = fs::File::create(&path)?;
        file.set_len((VIEW + 1) as u64)?;
        let args = json!({"base":"ignored","old_text":"a","text":"b"});
        let error = edit(&path, &args, VIEW).unwrap_err();
        assert!(format!("{error:#}").contains(&format!("exceeds {VIEW} byte edit limit")));
        assert_eq!(fs::metadata(&path)?.len(), (VIEW + 1) as u64);
        Ok(())
    }

    #[tokio::test]
    async fn truncated_log_still_shows_the_end_of_the_stream() -> Result<()> {
        let dir = tempdir()?;
        for extra in [1, 3 * VIEW + 7] {
            let mut output = vec![b'x'; LOG + extra];
            output.extend_from_slice("结束\n".as_bytes());
            let result = capture(output.as_slice(), dir.path()).await?;
            let end = output.len();
            assert_eq!(result["bytes"], end);
            assert_eq!(result["log_truncated"], true);
            assert_eq!(fs::read(result["log"].as_str().unwrap())?, output[..LOG]);
            assert_eq!(result["shown_ranges"][1], json!([end - VIEW / 2, end]));
            assert!(result["suffix"].as_str().unwrap().ends_with("结束\n"));
        }
        Ok(())
    }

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
