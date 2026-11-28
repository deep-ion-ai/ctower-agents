//! Ledger do Control Tower: persistência SQLite de projetos, work items,
//! sessões, decisões e eventos (spec §5).

mod backup;
mod checks;
mod decisions;
mod error;
mod events;
mod feedback_text;
#[doc(hidden)]
pub mod github;
mod handle;
mod hub_config;
mod pr_review;
#[doc(hidden)]
pub mod projects;
mod prune;
mod rules;
#[doc(hidden)]
pub mod schema;
mod sessions;
mod shared_files;
#[doc(hidden)]
pub mod sync;
mod tracker_mirror;
mod tree;
mod work_items;

pub use backup::{db_user_version, snapshot_db};
pub use checks::{
    checks_state, CheckSource, ChecksRead, ChecksState, PrCheck, PrChecks, PrChecksFetch,
    PrChecksSnapshot, PrChecksSummary,
};
pub use decisions::{Decision, DecisionScope, HubDecision, NewDecision};
pub use error::{LedgerError, Result};
pub use events::{Event, NewEvent};
pub use feedback_text::{
    check_log_text, neutralize, pr_feedback_text, CheckLogTail, FeedbackTextOptions, DATA_CLOSE,
    DATA_NOTICE, DATA_OPEN, EXTERNAL_NOTICE, MAX_BODY_BYTES,
};
pub use github::{
    gh_epic_merged_uid, gh_issue_closed_uid, gh_issue_gone_uid, gh_pr_uid, GithubApplied,
    GithubSnapshot, GoneIssue, IssueMeta, IssueRow, PrRow, SyncState, GH_ISSUE_GONE_CAUSE,
    GH_ISSUE_GONE_REASON,
};
pub use handle::{LedgerHandle, LedgerRead, READ_POOL_SIZE};
pub use hub_config::{
    connection_warnings, ConfigApplied, ConfigDone, ConfigProject, ConfigRemoved, ConfigResponse,
    DoneResponse,
};
pub use pr_review::{
    is_external_association, ChangesRequest, PrFeedback, PrReviews, ReviewTarget, ReviewThread,
    TRUSTED_ASSOCIATIONS,
};
#[cfg(any(test, feature = "test-support"))]
pub use projects::ProjectPatch;
pub use projects::{NewProject, Project};
pub use prune::{CleanupSummary, PruneReport, PruneSkip, PrunedSession};
pub use rules::{
    check_rules_size, ConfigRules, EpicRuleText, RuleText, RulesProposalChange, SessionRules,
    RULES_MAX_BYTES, RULES_REASON_MAX, RULES_WARN_BYTES,
};
pub use sessions::{NewSession, Session};
pub use shared_files::SharedFile;
pub use sync::{
    new_uid, project_key, work_item_key, DecisionChange, EventChange, IssueMirrorChange,
    LocationState, MirrorFeedback, MirrorPr, OutboxEntry, OutboxStats, PrMirrorChange,
    ProjectChange, SessionChange, SyncChange, TrackerStatusChange, WorkItemChange,
};
pub use tree::{DecisionCounts, ProjectTree, TreeNode, WorkItemSummary};
pub use work_items::WorkItem;

use rusqlite::{types::Type, Connection, OpenFlags, Row};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

#[doc(hidden)]
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Ledger {
    conn: Connection,
    /// Ambiente dono deste ledger (`<config_dir>/env_id`).
    env_id: String,
    /// Arquivo do banco: `None` em memória. Com ele, o [`LedgerHandle`] abre
    /// as conexões somente leitura do pool (#244).
    path: Option<PathBuf>,
}

impl Ledger {
    pub fn open(path: &Path, env_id: &str) -> Result<Self> {
        let conn = Connection::open(path)?;
        // Antes do WAL: trocar o journal_mode também pode esbarrar em lock.
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
        let mut ledger = Self::init(conn, env_id)?;
        ledger.path = Some(path.to_path_buf());
        Ok(ledger)
    }

    /// Conexão somente leitura ao banco de um ledger já aberto (e migrado)
    /// por [`Ledger::open`]: o pool de leitura do [`LedgerHandle`] (#244).
    /// No WAL, ela lê o último commit sem esperar o escritor; uma escrita por
    /// ela falha (`SQLITE_READONLY`).
    pub fn open_reader(path: &Path, env_id: &str) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "query_only", true)?;
        Ok(Ledger {
            conn,
            env_id: env_id.to_string(),
            path: Some(path.to_path_buf()),
        })
    }

    /// Arquivo do banco; `None` no ledger em memória.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Ledger em memória com um `env_id` aleatório (testes).
    pub fn open_in_memory() -> Result<Self> {
        Self::init(
            Connection::open_in_memory()?,
            &uuid::Uuid::new_v4().to_string(),
        )
    }

    /// Conexão crua: só para os testes de integração com o `ct-hub-store`.
    #[doc(hidden)]
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn init(conn: Connection, env_id: &str) -> Result<Self> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        schema::migrate(&conn)?;
        Ok(Ledger {
            conn,
            env_id: env_id.to_string(),
            path: None,
        })
    }
}

/// Lê uma coluna TEXT e converte via `FromStr` (enums do domínio).
#[doc(hidden)]
pub fn parse_col<T>(row: &Row, idx: usize) -> rusqlite::Result<T>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    let s: String = row.get(idx)?;
    s.parse::<T>()
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(e)))
}

/// Como `parse_col`, para coluna que aceita nulo.
#[doc(hidden)]
pub fn opt_parse_col<T>(row: &Row, idx: usize) -> rusqlite::Result<Option<T>>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    let s: Option<String> = row.get(idx)?;
    s.map(|s| s.parse::<T>())
        .transpose()
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(e)))
}

/// Lê o par de colunas (`tracker_kind`, `tracker_config`) a partir de `idx`.
#[doc(hidden)]
pub fn tracker_col(row: &Row, idx: usize) -> rusqlite::Result<ct_core::TrackerConfig> {
    let (kind, json): (String, String) = (row.get(idx)?, row.get(idx + 1)?);
    ct_core::TrackerConfig::from_columns(&kind, &json)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(e)))
}

/// Lê o par de colunas (`forge_kind`, `forge_config`) a partir de `idx`.
#[doc(hidden)]
pub fn forge_col(row: &Row, idx: usize) -> rusqlite::Result<ct_core::ForgeConfig> {
    let (kind, json): (String, String) = (row.get(idx)?, row.get(idx + 1)?);
    ct_core::ForgeConfig::from_columns(&kind, &json)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(e)))
}

/// Lê uma coluna TEXT contendo JSON.
#[doc(hidden)]
pub fn json_col<T: serde::de::DeserializeOwned>(row: &Row, idx: usize) -> rusqlite::Result<T> {
    let s: String = row.get(idx)?;
    serde_json::from_str(&s)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, Box::new(e)))
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub fn ledger_with_project() -> (Ledger, Project) {
        let ledger = Ledger::open_in_memory().unwrap();
        let project = ledger
            .add_project(&NewProject {
                name: "demo".into(),
                gh_owner: "deep-ion-ai".into(),
                gh_repo: "demo".into(),
                repo_path: "/home/u/projetos/demo".into(),
                base_branch: "develop".into(),
                protected_branches: vec!["develop".into(), "main".into()],
            })
            .unwrap();
        (ledger, project)
    }
}
