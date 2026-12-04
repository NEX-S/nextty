use anyhow::{Context, Result, ensure};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::tool::{parse_json_object, schema_for_type},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

#[derive(serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct Report {
    observed: String,
    expected: String,
    reproduce: String,
}

struct Inbox(PathBuf);
const TOOL: &str = "report_harness_issue";

impl ServerHandler for Inbox {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(vec![Tool::new(
            TOOL,
            "Report a reproducible nextty defect, not a failure in the user's project. Provide observed and expected behavior and short synthetic reproduction steps. Omit credentials, user data, transcripts and raw logs. This files a local report, not a fix.",
            schema_for_type::<Report>(),
        )]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != TOOL {
            return Err(ErrorData::invalid_params("unknown feedback tool", None));
        }
        let report = parse_json_object(request.arguments.unwrap_or_default())?;
        let path = self.0.clone();
        let written = tokio::task::spawn_blocking(move || record(&path, report))
            .await
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(match written {
            Ok(id) => CallToolResult::success(vec![ContentBlock::text(format!("feedback:{id}"))]),
            Err(e) => CallToolResult::error(vec![ContentBlock::text(format!("{e:#}"))]),
        }
        .into())
    }
}

fn record(path: &Path, report: Report) -> Result<i64> {
    let fields = [&report.observed, &report.expected, &report.reproduce].map(|s| s.trim());
    ensure!(
        fields.iter().all(|s| !s.is_empty() && s.len() <= 4096),
        "observed, expected and reproduce must each contain 1 to 4096 bytes of text"
    );
    let mut db = Connection::open(path)
        .with_context(|| format!("open feedback inbox {}", path.display()))?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS feedback (
        id INTEGER PRIMARY KEY, observed TEXT NOT NULL, expected TEXT NOT NULL, reproduce TEXT NOT NULL,
        UNIQUE(observed,expected,reproduce))")?;
    let id = tx.query_row("INSERT INTO feedback(observed,expected,reproduce) VALUES (?1,?2,?3)
        ON CONFLICT(observed,expected,reproduce) DO UPDATE SET observed=excluded.observed RETURNING id",
        fields, |row| row.get(0))?;
    // RETURNING yields a row before SQLite knows whether the commit can acquire its lock.
    tx.commit()?;
    Ok(id)
}

#[tokio::main(flavor = "current_thread")]
pub async fn feedback_mcp(path: PathBuf) -> Result<()> {
    ensure!(
        path.is_absolute(),
        "feedback inbox must be an absolute database path"
    );
    if let rmcp::service::QuitReason::JoinError(e) = Inbox(path)
        .serve(rmcp::transport::stdio_pipes())
        .await?
        .waiting()
        .await?
    {
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn no_receipt_when_a_reader_blocks_commit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("inbox.db");
    let report = |s: &str| Report {
        observed: s.into(),
        expected: "exit status".into(),
        reproduce: "run the fixture".into(),
    };
    let first = record(&path, report("first"))?;
    let db = Connection::open(&path)?;
    db.execute_batch("BEGIN; SELECT * FROM feedback")?;
    assert!(record(&path, report("second")).is_err());
    db.execute_batch("ROLLBACK")?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM feedback", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert_eq!(record(&path, report("first"))?, first);
    Ok(())
}
