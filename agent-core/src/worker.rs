use crate::{files, tools};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File},
    io::{ErrorKind, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::PermissionsExt,
    },
    path::Path,
};
use tempfile::TempDir;
use tokio::process::Command;

const MAX_BYTES: usize = 1024 * 1024;

#[derive(Clone, serde::Deserialize)]
pub(crate) struct Source {
    pub path: String,
    pub base: String,
}

pub(crate) struct Workspace {
    dir: TempDir,
    writes: BTreeMap<String, String>,
}

// Resolve beneath an open directory in one kernel operation; a concurrent rename
// must not turn an assigned path into a symlink to an unassigned file.
fn source(root: &File, name: &str) -> std::io::Result<File> {
    let name = CString::new(name)?;
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_RDONLY | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS;
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            name.as_ptr(),
            &how,
            size_of_val(&how),
        )
    };
    if fd == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd as _) })
    }
}

impl Workspace {
    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(crate) fn new(
        root: &Path,
        assigned: &[Source],
        writes: &[String],
    ) -> Result<(Self, Vec<Value>)> {
        let mut pending: std::collections::HashSet<_> = writes.iter().collect();
        let mut writes = BTreeMap::new();
        let root = File::open(root)?;
        let dir = tempfile::tempdir()?;
        let mut remaining = MAX_BYTES;
        let mut excerpts = Vec::with_capacity(assigned.len());
        for Source { path: name, base } in assigned {
            ensure!(
                name.split('/').all(|p| !matches!(p, "" | "." | "..")),
                "expected a normalized relative path: {name}"
            );
            let writable = pending.remove(name);
            if writable {
                writes.insert(name.clone(), base.clone());
            }
            let dest = dir.path().join(name);
            fs::create_dir_all(dest.parent().unwrap())?;
            let file = match source(&root, name) {
                Ok(f) => f,
                Err(e) if e.kind() == ErrorKind::NotFound && base == "missing" => {
                    ensure!(writable, "assigned file version changed: {name}");
                    excerpts.push(tools::excerpt(Path::new(name), base, 0, 0, &[])?);
                    continue;
                }
                Err(e) => return Err(e).with_context(|| format!("open assigned file {name}")),
            };
            let meta = file.metadata()?;
            ensure!(meta.is_file(), "not a regular file: {name}");
            let mut text = String::new();
            file.take(remaining as u64 + 1)
                .read_to_string(&mut text)
                .with_context(|| format!("read assigned UTF-8 file {name}"))?;
            ensure!(
                text.len() <= remaining,
                "worker inputs exceed {MAX_BYTES} bytes"
            );
            ensure!(
                files::version(text.as_bytes()) == *base,
                "assigned file version changed: {name}"
            );
            remaining -= text.len();
            // Produce the same first read from the verified bytes, in the staging job.
            let view = &text.as_bytes()[..text.len().min(tools::VIEW)];
            excerpts.push(tools::excerpt(
                Path::new(name),
                base,
                text.len() as u64,
                0,
                view,
            )?);
            fs::write(&dest, text)?;
            fs::set_permissions(
                dest,
                fs::Permissions::from_mode(0o600 | (meta.permissions().mode() & 0o100)),
            )?;
        }
        if let Some(name) = pending.into_iter().next() {
            anyhow::bail!("write target not assigned: {name}");
        }
        Ok((Self { dir, writes }, excerpts))
    }

    pub(crate) fn edit(&self, args: &Value) -> Result<Value> {
        let name = args["path"].as_str().context("edit.path required")?;
        ensure!(self.writes.contains_key(name), "write not assigned: {name}");
        let base = tools::edit(&self.dir.path().join(name), args, MAX_BYTES)?;
        Ok(json!({"path":name,"base":base}))
    }

    pub(crate) async fn check(&self, argv: &[String], session_dir: &Path) -> Result<Value> {
        ensure!(!argv.is_empty(), "empty worker check command");
        let mut cmd = Command::new("/usr/bin/bwrap");
        cmd.env_clear().current_dir("/").args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--new-session",
            "--die-with-parent",
        ]);
        for dir in ["/usr/bin", "/usr/lib", "/bin", "/lib"] {
            cmd.args(["--ro-bind", dir, dir]);
        }
        for dir in ["/usr/lib64", "/lib64"] {
            cmd.args(["--ro-bind-try", dir, dir]);
        }
        cmd.args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"])
            .args([
                "--setenv",
                "HOME",
                "/tmp",
                "--setenv",
                "PATH",
                "/usr/bin:/bin",
                "--ro-bind",
            ])
            .arg(self.dir.path())
            .args(["/workspace", "--chdir", "/workspace", "--"])
            .args(argv);
        tools::capture_command(cmd, session_dir).await
    }

    pub(crate) fn patch(&self) -> Result<Value> {
        let mut changes = Vec::new();
        for (name, base) in &self.writes {
            match fs::read_to_string(self.dir.path().join(name)) {
                Ok(text) if files::version(text.as_bytes()) != *base => {
                    changes.push(json!({"path":name,"base":base,"text":text}))
                }
                Ok(_) => (),
                Err(e) if e.kind() == ErrorKind::NotFound && base == "missing" => (),
                Err(e) => return Err(e).with_context(|| format!("worker result {name}")),
            }
        }
        Ok(Value::Array(changes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_evidence_keeps_assignment_order_and_utf8_boundaries() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let prefix = "x".repeat(tools::VIEW - 1);
        let text = format!("{prefix}中");
        fs::write(parent.path().join("a"), &text)?;
        let files = [
            Source {
                path: "new".into(),
                base: "missing".into(),
            },
            Source {
                path: "a".into(),
                base: files::version(text.as_bytes()),
            },
        ];
        let writes = ["new".into()];
        let (_, evidence) = Workspace::new(parent.path(), &files, &writes)?;
        assert_eq!(evidence[0]["path"], "new");
        assert_eq!(evidence[0]["base"], "missing");
        assert_eq!(evidence[1]["path"], "a");
        assert_eq!(evidence[1]["text"], prefix);
        assert_eq!(evidence[1]["truncated"], true);
        assert!(Workspace::new(parent.path(), &files, &[]).is_err());
        fs::write(parent.path().join("a"), format!("{prefix}文"))?;
        assert!(Workspace::new(parent.path(), &files, &writes).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn checked_patch_keeps_parent_private() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let base = files::version(b"uncommitted");
        fs::write(parent.path().join("module"), "uncommitted")?;
        fs::write(parent.path().join("sibling"), "private")?;
        let assigned = [Source {
            path: "module".into(),
            base: base.clone(),
        }];
        let (worker, _) = Workspace::new(parent.path(), &assigned, &["module".into()])?;
        worker.edit(
            &json!({"path":"module","base":base,"old_text":"uncommitted","text":"candidate"}),
        )?;
        let argv = [
            "sh",
            "-eu",
            "-c",
            r#"test "$(cat module)" = candidate
               test ! -e sibling
               test ! -e "$1/sibling"
               test ! -e "/proc/1/root$1/sibling"
               if (printf bad > module) 2>/dev/null; then exit 1; fi
               printf scratch > "$HOME/test"
               test -z "${LLMUX_API_KEY:-}""#,
            "verify",
            parent.path().to_str().unwrap(),
        ]
        .map(String::from);
        let receipt = worker.check(&argv, parent.path()).await?;
        assert_eq!(receipt["exit_code"], 0, "{receipt}");
        assert_eq!(
            worker.patch()?,
            json!([{"path":"module","base":base,"text":"candidate"}])
        );
        assert_eq!(
            fs::read_to_string(parent.path().join("module"))?,
            "uncommitted"
        );
        Ok(())
    }
}
