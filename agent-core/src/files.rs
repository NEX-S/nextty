use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
use tempfile::NamedTempFile;

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(DIGITS[usize::from(byte >> 4)] as char);
        output.push(DIGITS[usize::from(byte & 15)] as char);
    }
    output
}

pub fn version(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub fn replacement<'a>(text: &'a str, old: &str, new: &'a str) -> std::io::Result<[&'a str; 3]> {
    let Some(start) = memchr::memmem::find(text.as_bytes(), old.as_bytes()) else {
        return Err(std::io::Error::other("old_text was not found"));
    };
    // A second occurrence can overlap the first one (e.g. "aa" in "aaa").
    if memchr::memmem::rfind(text.as_bytes(), old.as_bytes()) != Some(start) {
        return Err(std::io::Error::other("old_text occurs more than once"));
    }
    Ok([&text[..start], new, &text[start + old.len()..]])
}

pub fn same_file(before: &Metadata, after: &Metadata) -> bool {
    before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.len() == after.len()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
}

/// Reject oversized edit targets before hashing or reading the whole file.
pub fn check_edit_size(path: &Path, limit: usize) -> Result<()> {
    match fs::metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file(),
                "{} is not a regular file",
                path.display()
            );
            ensure!(
                metadata.len() <= limit as u64,
                "file exceeds {limit} byte edit limit"
            );
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| path.display().to_string()),
    }
}

/// Hash and select the excerpt from the same stream, including the bytes outside the view.
pub fn observe(path: &Path, offset: u64, limit: usize) -> Result<(String, u64, Vec<u8>)> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(("missing".into(), 0, vec![])),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "{} is not a regular file",
        path.display()
    );
    let mut hash = Sha256::new();
    let mut total: u64 = 0;
    let mut excerpt = Vec::new();
    let mut buf = [0; 32768];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        let start = offset.saturating_sub(total).min(n as u64) as usize;
        let count = (n - start).min(limit - excerpt.len());
        excerpt.extend_from_slice(&buf[start..start + count]);
        total += n as u64;
    }
    let after =
        fs::metadata(path).with_context(|| format!("{} changed during read", path.display()))?;
    ensure!(
        same_file(&metadata, &after),
        "{} changed during read",
        path.display()
    );
    Ok((hex(&hash.finalize()), total, excerpt))
}

pub fn snapshot(path: &Path) -> Result<String> {
    Ok(observe(path, 0, 0)?.0)
}

pub async fn verify(versions: BTreeMap<String, String>) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        for (path, expected) in versions {
            ensure!(
                snapshot(Path::new(&path))? == expected,
                "file version changed: {path}"
            );
        }
        Ok(())
    })
    .await?
}

pub fn replace(path: &Path, base: &str, text: &str) -> Result<String> {
    // Replace the target, not the directory entry of a symlink selected in the editor.
    let target = match path.canonicalize() {
        Ok(target) => target,
        Err(e) if e.kind() == ErrorKind::NotFound => path.into(),
        Err(e) => return Err(e.into()),
    };
    let parent = target.parent().context("file has no parent directory")?;
    let mode = if base != "missing" {
        if snapshot(&target)? != base {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                format!("file changed since read: {}", path.display()),
            )
            .into());
        }
        Some(target.metadata()?.permissions().mode() & 0o777)
    } else {
        None
    };
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(text.as_bytes())?;
    if let Some(mode) = mode {
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    tmp.as_file().sync_all()?;
    if base == "missing" {
        tmp.persist_noclobber(&target)?;
    } else {
        tmp.persist(&target)?;
    }
    File::open(parent)?.sync_all()?;
    Ok(version(text.as_bytes()))
}
