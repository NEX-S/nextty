use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::Value;
use std::{
    fs,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

pub struct Event<'a> {
    pub kind: &'a str,
    pub key: Option<&'a str>,
    pub body: &'a str,
}

pub enum History {
    Resume,
    Replay,
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;
#[derive(Clone)]
pub struct Store {
    tx: mpsc::Sender<Job>,
    pub dir: PathBuf,
}

impl Store {
    pub async fn open(sessions: &Path, resume: Option<&str>) -> Result<Self> {
        let dir = match resume {
            Some(id) => {
                ensure!(
                    Path::new(id).components().count() == 1
                        && matches!(
                            Path::new(id).components().next(),
                            Some(Component::Normal(_))
                        ),
                    "invalid session id"
                );
                sessions.join(id)
            }
            None => {
                fs::create_dir_all(sessions)?;
                tempfile::Builder::new()
                    .prefix("s-")
                    .tempdir_in(sessions)?
                    .keep()
            }
        };
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
        if resume.is_none() {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let path = dir.join("session.db");
        let (tx, mut rx) = mpsc::channel::<Job>(8);
        let (ready, wait) = oneshot::channel();
        std::thread::Builder::new().name("session-db".into()).spawn(move || {
            let open = || -> Result<_> {
                let db = Connection::open_with_flags(&path, flags).with_context(|| path.display().to_string())?;
                db.busy_timeout(Duration::ZERO)?;
                db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA locking_mode=EXCLUSIVE;
                    BEGIN EXCLUSIVE;
                    CREATE TABLE IF NOT EXISTS events (seq INTEGER PRIMARY KEY, task TEXT NOT NULL,
                    kind TEXT NOT NULL, op_key TEXT, body TEXT NOT NULL CHECK(json_valid(body)), UNIQUE(task,kind,op_key));
                    COMMIT;").context("cannot acquire session (already open or unavailable)")?;
                Ok(db)
            };
            match open() {
                Ok(mut db) => { let _ = ready.send(Ok(())); while let Some(job) = rx.blocking_recv() { job(&mut db); } }
                Err(e) => { let _ = ready.send(Err(e)); }
            }
        })?;
        wait.await??;
        Ok(Self { tx, dir })
    }
    async fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move |db| {
                let _ = tx.send(f(db));
            }))
            .await
            .map_err(|_| anyhow::anyhow!("session writer stopped"))?;
        rx.await?
    }
    pub async fn record(
        &self,
        task: &str,
        kind: &str,
        key: Option<&str>,
        body: Value,
    ) -> Result<i64> {
        let (task, kind, key) = (task.to_owned(), kind.to_owned(), key.map(str::to_owned));
        self.with(move |db| {
            db.execute(
                "INSERT INTO events(task,kind,op_key,body) VALUES (?1,?2,?3,?4)",
                params![task, kind, key, body.to_string()],
            )?;
            Ok(db.last_insert_rowid())
        })
        .await
    }
    pub async fn events<T: Default + Send + 'static>(
        &self,
        history: History,
        mut apply: impl FnMut(&mut T, Event<'_>) -> Result<()> + Send + 'static,
    ) -> Result<T> {
        self.with(move |db| {
            // Charges cover all tasks, even after rewind. Only the active root is replayed.
            let mut query = db.prepare(match history {
                History::Resume => {
                    "SELECT kind,op_key,body FROM events
                 WHERE (task='root' AND kind='Session')
                    OR (task='root' AND kind='Result' AND op_key IN (
                        SELECT op_key FROM events WHERE task='root' AND kind='Intent'
                         AND json_extract(body,'$.name')='read'))
                    OR (task='session' AND kind='ModelSettings')
                    OR kind IN ('Reserve','Usage') ORDER BY seq"
                }
                History::Replay => {
                    // Sort only sequence numbers, not entire tool results and model replies.
                    "SELECT kind,op_key,body FROM events WHERE seq IN (
                        SELECT seq FROM events WHERE task='root'
                         AND kind IN ('Input','Acceptance','Response','Intent','Result')
                    ) ORDER BY seq"
                }
            })?;
            let mut rows = query.query([])?;
            let mut state = T::default();
            while let Some(r) = rows.next()? {
                apply(
                    &mut state,
                    Event {
                        kind: r.get_ref(0)?.as_str()?,
                        key: r.get_ref(1)?.as_str_or_null()?,
                        body: r.get_ref(2)?.as_str()?,
                    },
                )?;
            }
            Ok(state)
        })
        .await
    }

    pub async fn worker_result(&self, key: &str) -> Result<Option<Value>> {
        let key = key.to_owned();
        self.with(move |db| {
            let body: Option<String> = db.query_row(
                "SELECT body FROM events WHERE task='root' AND kind='WorkerResult' AND op_key=?1",
                [key], |row| row.get(0),
            ).optional()?;
            Ok(body.as_deref().map(serde_json::from_str).transpose()?)
        })
        .await
    }

    pub async fn replace_turn(&self, turn: u64, next: u64, input: String) -> Result<()> {
        self.with(move |db| {
            let tx = db.transaction()?;
            let start: i64 = tx.query_row(
                "SELECT seq FROM events WHERE task='root' AND kind='Input' AND op_key=?1",
                [turn.to_string()], |row| row.get(0),
            ).context("turn is not in the active conversation")?;
            // Keep the audit trail and model charges. Only the active branch is replayed.
            tx.execute(
                "UPDATE events SET task='rewound:'||seq WHERE task='root' AND seq>=?1 AND kind NOT IN ('Usage','Reserve')",
                [start],
            )?;
            tx.execute(
                "INSERT INTO events(task,kind,op_key,body) VALUES ('root','Input',?1,?2)",
                params![next.to_string(), input],
            )?;
            tx.commit()?;
            Ok(())
        }).await
    }
}
