use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum End {
    Answered,
    Blocked { call: String },
    TimedOut { call: String },
    Stopped,
    Failed { reason: String },
}

pub struct Event<'a> {
    pub kind: &'a str,
    pub key: Option<&'a str>,
    pub body: &'a str,
}

pub struct Recorded<T> {
    pub body: T,
    pub json: String,
}

pub enum History {
    Resume,
    Replay,
}

type Job = Box<dyn FnOnce(&mut Connection, &mut i64) + Send>;

fn insert(db: &Connection, task: &str, kind: &str, key: Option<&str>, json: &str) -> Result<()> {
    db.prepare_cached("INSERT INTO events(task,kind,op_key,body) VALUES (?1,?2,?3,?4)")?
        .execute(params![task, kind, key, json])?;
    Ok(())
}

#[derive(Clone)]
pub struct Store {
    tx: mpsc::Sender<Job>,
    pub dir: PathBuf,
}

fn open_journal(sessions: &Path, resume: Option<&str>) -> Result<(PathBuf, Connection, i64)> {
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
    let db =
        Connection::open_with_flags(&path, flags).with_context(|| path.display().to_string())?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch(
        "PRAGMA journal_mode=DELETE;
         PRAGMA synchronous=FULL;
         PRAGMA locking_mode=EXCLUSIVE;
         BEGIN EXCLUSIVE;
         CREATE TABLE IF NOT EXISTS events (
            seq INTEGER PRIMARY KEY, task TEXT NOT NULL, kind TEXT NOT NULL,
            op_key TEXT, body TEXT NOT NULL CHECK(json_valid(body)), UNIQUE(task,kind,op_key)
         );
         COMMIT;",
    )
    .context("cannot acquire session (already open or unavailable)")?;
    let goal = db.query_row(
        "SELECT coalesce(json_extract(body,'$.goal'),0) FROM events WHERE task='root' AND kind='Input' ORDER BY seq DESC LIMIT 1",
        [], |row| row.get(0),
    ).optional()?.unwrap_or(0);
    Ok((dir, db, goal))
}

impl Store {
    pub async fn open(sessions: &Path, resume: Option<&str>) -> Result<Self> {
        let sessions = sessions.to_owned();
        let resume = resume.map(str::to_owned);
        let (tx, mut rx) = mpsc::channel::<Job>(8);
        let (ready, wait) = oneshot::channel();
        std::thread::Builder::new()
            .name("session-db".into())
            .spawn(move || match open_journal(&sessions, resume.as_deref()) {
                Ok((dir, mut db, mut goal)) => {
                    let _ = ready.send(Ok(dir));
                    while let Some(job) = rx.blocking_recv() {
                        job(&mut db, &mut goal);
                    }
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })?;
        Ok(Self {
            tx,
            dir: wait.await??,
        })
    }

    async fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection, &mut i64) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move |db, goal| {
                let _ = tx.send(f(db, goal));
            }))
            .await
            .map_err(|_| anyhow::anyhow!("session writer stopped"))?;
        rx.await?
    }
    pub async fn record<T: serde::Serialize + Send + 'static>(
        &self,
        task: &str,
        kind: &'static str,
        key: Option<&str>,
        body: T,
    ) -> Result<Recorded<T>> {
        let (task, key) = (task.to_owned(), key.map(str::to_owned));
        self.with(move |db, _| {
            let json = serde_json::to_string(&body)?;
            insert(db, &task, kind, key.as_deref(), &json)?;
            Ok(Recorded { body, json })
        })
        .await
    }

    // Journal every attempt, even if cancellation or a disconnect prevents a Usage event.
    pub async fn reserve(&self, task: &str, amount: u64) -> Result<i64> {
        let task = task.to_owned();
        self.with(move |db, goal| {
            let body = json!({"goal": *goal, "amount": amount});
            insert(db, &task, "Reserve", None, &body.to_string())?;
            Ok(db.last_insert_rowid())
        })
        .await
    }

    pub async fn settle(&self, task: &str, seq: i64, mut body: Value) -> Result<()> {
        let task = task.to_owned();
        self.with(move |db, current_goal| {
            body["goal"] = json!(*current_goal);
            insert(
                db,
                &task,
                "Usage",
                Some(&seq.to_string()),
                &body.to_string(),
            )
        })
        .await
    }
    pub async fn events<T: Default + Send + 'static>(
        &self,
        history: History,
        mut apply: impl FnMut(&mut T, Event<'_>) -> Result<()> + Send + 'static,
    ) -> Result<T> {
        self.with(move |db, _| {
            let mut query = db.prepare(match history {
                History::Resume => {
                    "SELECT kind,op_key,body FROM events
                 WHERE (task='root' AND kind='Session')
                    OR (task='root' AND kind='Result' AND op_key IN (
                        SELECT op_key FROM events WHERE task='root' AND kind='Intent'
                         AND json_extract(body,'$.name')='read'))
                    OR (task='session' AND kind='ModelSettings') ORDER BY seq"
                }
                History::Replay => {
                    // Sort only sequence numbers, not entire tool results and model replies.
                    "SELECT kind,op_key,body FROM events WHERE seq IN (
                        SELECT seq FROM events WHERE task='root'
                         AND kind IN ('Input','Acceptance','Response','Intent','Result','Window','End')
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
        self.with(move |db, _| {
            let body: Option<String> = db.query_row(
                "SELECT body FROM events WHERE task='root' AND kind='WorkerResult' AND op_key=?1",
                [key], |row| row.get(0),
            ).optional()?;
            Ok(body.as_deref().map(serde_json::from_str).transpose()?)
        })
        .await
    }

    // The first input's sequence number identifies the task, even if that input
    // is later rewound. The writer owns both that boundary and its charges.
    pub async fn input(
        &self,
        turn: Option<u64>,
        rewind: Option<u64>,
        mut body: Value,
        steering: bool,
    ) -> Result<Value> {
        self.with(move |db, current_goal| {
            let tx = db.transaction()?;
            let goal = if let Some(previous) = rewind {
                let (start, goal): (i64,i64) = tx.query_row(
                    "SELECT seq,coalesce(json_extract(body,'$.goal'),0) FROM events WHERE task='root' AND kind='Input' AND op_key=?1",
                    [previous.to_string()], |row| Ok((row.get(0)?,row.get(1)?)),
                ).context("turn is not in the active conversation")?;
                tx.execute(
                    "UPDATE events SET task='rewound:'||seq WHERE task='root' AND seq>=?1 AND kind NOT IN ('Usage','Reserve')",
                    [start],
                )?;
                goal
            } else {
                let new_task = tx.query_row(
                    "SELECT kind='End' AND json_extract(body,'$.status') IN ('answered','failed')
                     FROM events WHERE task='root' AND kind IN ('Input','End') ORDER BY seq DESC LIMIT 1",
                    [], |row| row.get::<_,bool>(0)
                ).optional()?;
                if new_task.is_none() || (!steering && new_task == Some(true)) {
                    tx.query_row("SELECT coalesce(max(seq),0)+1 FROM events", [], |row| row.get(0))?
                } else {
                    *current_goal
                }
            };
            body["goal"] = json!(goal);
            insert(&tx, "root", "Input", turn.map(|n|n.to_string()).as_deref(), &body.to_string())?;
            tx.commit()?;
            *current_goal = goal;
            Ok(body)
        }).await
    }

    pub async fn end(&self, end: End) -> Result<()> {
        self.with(move |db, current_goal| {
            let tx = db.transaction()?;
            let latest:Option<(i64,bool)> = tx.query_row(
                "SELECT seq,kind='End' FROM events WHERE task='root' AND kind IN ('Input','End') ORDER BY seq DESC LIMIT 1",
                [], |row| Ok((row.get(0)?,row.get(1)?))
            ).optional()?;
            if matches!(end,End::Stopped) && latest.is_none_or(|(_,ended)| ended) {
                return Ok(());
            }
            let (seq,ended)=latest.context("missing task input")?;
            ensure!(!ended, "task has already ended");
            if let End::Blocked {call} = &end {
                insert(&tx,"root","Result",Some(call),r#"{"blocked":true}"#)?;
            } else if let End::TimedOut {call} = &end {
                insert(&tx,"root","Result",Some(call),r#"{"outcome":"timeout"}"#)?;
            }
            let mut body = json!(end);
            body["goal"] = json!(*current_goal);
            insert(&tx, "root", "End", Some(&seq.to_string()), &body.to_string())?;
            tx.commit()?;
            Ok(())
        }).await
    }
}

#[cfg(test)]
#[tokio::test]
async fn charges_follow_the_original_task_through_steering_and_rewind() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path(), None).await?;
    let input = json!({"text":"task"});
    let first = store.input(Some(1), None, input.clone(), false).await?;
    let reservation = store.reserve("root", 200_000).await?;
    store
        .settle(
            "root",
            reservation,
            json!({"reserved":200_000,"usage":{"total_tokens":187_647}}),
        )
        .await?;
    store.reserve("worker", 70_000).await?;
    store.input(Some(2), None, input.clone(), true).await?;
    store.reserve("root", 10_000).await?;
    store.end(End::Answered).await?;
    let next = store.input(Some(3), None, input.clone(), false).await?;
    assert_ne!(first["goal"], next["goal"]);
    store.reserve("root", 100_307).await?;
    let rewind = store.input(Some(4), Some(1), input, false).await?;
    assert_eq!(first["goal"], rewind["goal"]);
    store.reserve("root", 10_000).await?;
    store
        .with(|db, goal| {
            let charges: i64 = db.query_row(
                "SELECT sum(json_extract(body,'$.amount')) FROM events
                 WHERE kind='Reserve' AND json_extract(body,'$.goal')=?1",
                [*goal],
                |row| row.get(0),
            )?;
            assert_eq!(charges, 290_000);
            Ok(())
        })
        .await
}

#[cfg(test)]
#[tokio::test]
async fn cancelled_settlement_is_recorded_once_for_its_own_reservation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path(), None).await?;
    let first = store.reserve("root", 140_000).await?;
    store.reserve("worker", 10_000).await?;

    // Hold the writer until the caller has dropped the queued settlement.
    let (release, wait) = oneshot::channel();
    store
        .tx
        .send(Box::new(move |_, _| wait.blocking_recv().unwrap()))
        .await
        .unwrap();
    let receipt = serde_json::json!({"reserved":140_000,"usage":{"total_tokens":2_000}});
    tokio::select! {
        biased;
        result = store.settle("root", first, receipt.clone()) => panic!("{result:?}"),
        _ = std::future::ready(()) => {}
    }
    release.send(()).unwrap();

    store.reserve("root", 140_000).await?;
    assert!(store.settle("root", first, receipt).await.is_err());
    store
        .with(move |db, _| {
            let usage: (i64, i64) = db.query_row(
                "SELECT cast(op_key as integer), json_extract(body,'$.usage.total_tokens')
                 FROM events WHERE kind='Usage'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(usage, (first, 2_000));
            Ok(())
        })
        .await
}
