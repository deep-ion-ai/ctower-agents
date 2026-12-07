//! Aviso de caminhos sensíveis (#127, épico #135). A lista fica no cadastro
//! do projeto (`HubProject.sensitive_paths`) e os arquivos de cada PR em
//! `pr_files`, lidos pelo sync do GitHub. O casamento é feito na leitura,
//! com a lista de agora. Projeto com a lista vazia não tem alvos: nenhuma
//! chamada ao GitHub.

use super::{Hub, HubProject};
use crate::{LedgerError, Result};
use ct_core::{ForgeKind, TrackerKind};
use ct_gh::files::{FilesTarget, PrFiles};
use rusqlite::params;
use serde::{Deserialize, Serialize};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// O PR mesclado ou fechado ainda é lido por este tempo: ele pode ter
/// mudado e sido mesclado entre dois ciclos do sync.
const READ_CLOSED_MS: i64 = DAY_MS;

/// O PR mesclado ou fechado ainda aparece por este tempo: as decisões dele
/// podem ser revisadas depois do merge.
const SHOW_CLOSED_MS: i64 = 30 * DAY_MS;

/// PR de um work item que altera caminhos sensíveis (`hub.prs.sensitive`),
/// ou cujos arquivos o sync ainda não leu (`pending`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SensitivePr {
    pub owner: String,
    pub repo: String,
    /// Número da issue ligada (o work item do PR).
    pub issue: i64,
    pub pr_number: i64,
    pub open: bool,
    pub head_sha: Option<String>,
    /// Arquivos do PR que estão na lista do projeto, em ordem.
    pub files: Vec<String>,
    /// O PR passa do limite de arquivos do GitHub: `files` pode estar
    /// incompleto.
    pub truncated: bool,
    /// O PR mudou e os arquivos ainda não foram lidos: `files` é o da
    /// leitura anterior (ou vazio).
    pub pending: bool,
}

/// Lista nova do projeto, conferida: só em projetos GitHub + GitHub, que o
/// hub sincroniza.
pub(super) fn checked_sensitive(cur: &HubProject, paths: &[String]) -> Result<Vec<String>> {
    let paths = ct_core::normalize_sensitive_paths(paths).map_err(LedgerError::Conflict)?;
    if !paths.is_empty() && !reads_files(cur) {
        return Err(LedgerError::Conflict(
            "caminhos sensíveis: só em projetos GitHub + GitHub".into(),
        ));
    }
    Ok(paths)
}

fn reads_files(p: &HubProject) -> bool {
    p.forge.kind() == ForgeKind::Github && p.tracker.kind() == TrackerKind::Github
}

impl Hub {
    /// Grava a lista (dentro da transação de `update_project`). Vazia =
    /// aviso desligado, também onde há lista padrão.
    pub(super) fn set_sensitive_paths_in_tx(&self, key: &str, paths: &[String]) -> Result<()> {
        self.conn.execute(
            "UPDATE project SET sensitive_paths = ?2 WHERE key = ?1 AND deleted_at IS NULL",
            params![
                key,
                serde_json::to_string(paths).expect("Vec<String> serializa")
            ],
        )?;
        Ok(())
    }

    /// PRs cujos arquivos o sync deve (re)ler: os abertos (e os encerrados
    /// há pouco) que mudaram desde a última leitura. Sem lista, nenhum.
    pub fn pr_files_targets(&self, project: &HubProject, now: i64) -> Result<Vec<FilesTarget>> {
        if project.sensitive_paths.is_empty() || !reads_files(project) {
            return Ok(vec![]);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT c.number, c.updated_at, f.etag FROM pr_cache c
             JOIN work_item w ON w.id = c.work_item_id
             LEFT JOIN pr_files f ON f.project_id = c.project_id AND f.pr_number = c.number
             WHERE c.project_id = ?1 AND (c.state = 'open' OR c.updated_at >= ?2)
               AND f.pr_updated_at IS NOT c.updated_at
             ORDER BY c.number",
        )?;
        let rows = stmt.query_map(params![project.id, now - READ_CLOSED_MS], |r| {
            Ok(FilesTarget {
                number: r.get(0)?,
                updated_at: r.get(1)?,
                etag: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Grava o que o sync leu. PR que saiu do espelho fica de fora.
    pub fn apply_pr_files(&self, project_id: i64, read: &[PrFiles]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for r in read {
            match &r.list {
                None => self.conn.execute(
                    "UPDATE pr_files SET pr_updated_at = ?3
                     WHERE project_id = ?1 AND pr_number = ?2",
                    params![project_id, r.number, r.pr_updated_at],
                )?,
                Some(l) => self.conn.execute(
                    "INSERT OR REPLACE INTO pr_files
                       (project_id, pr_number, pr_updated_at, files, truncated, etag)
                     SELECT project_id, number, ?3, ?4, ?5, ?6 FROM pr_cache
                      WHERE project_id = ?1 AND number = ?2",
                    params![
                        project_id,
                        r.number,
                        r.pr_updated_at,
                        serde_json::to_string(&l.files).expect("Vec<String> serializa"),
                        l.truncated,
                        l.etag
                    ],
                )?,
            };
        }
        tx.commit()?;
        Ok(())
    }

    /// `hub.prs.sensitive`: os PRs com aviso, de todos os projetos com lista.
    pub fn sensitive_prs(&self, now: i64) -> Result<Vec<SensitivePr>> {
        let mut out = Vec::new();
        for p in self.list_projects()? {
            if p.sensitive_paths.is_empty() || !reads_files(&p) {
                continue;
            }
            let mut stmt = self.conn.prepare_cached(
                "SELECT w.gh_number, c.number, c.state = 'open', c.head_sha,
                        coalesce(f.files, '[]'), coalesce(f.truncated, 0),
                        f.pr_updated_at IS NOT c.updated_at
                          AND (c.state = 'open' OR c.updated_at >= ?3)
                 FROM pr_cache c
                 JOIN work_item w ON w.id = c.work_item_id
                 LEFT JOIN pr_files f ON f.project_id = c.project_id AND f.pr_number = c.number
                 WHERE c.project_id = ?1 AND (c.state = 'open' OR c.updated_at >= ?2)
                 ORDER BY c.number",
            )?;
            let rows = stmt.query_map(
                params![p.id, now - SHOW_CLOSED_MS, now - READ_CLOSED_MS],
                |r| {
                    let files: Vec<String> = crate::json_col(r, 4)?;
                    Ok(SensitivePr {
                        owner: p.gh_owner.clone(),
                        repo: p.gh_repo.clone(),
                        issue: r.get(0)?,
                        pr_number: r.get(1)?,
                        open: r.get(2)?,
                        head_sha: r.get(3)?,
                        files: files
                            .into_iter()
                            .filter(|f| ct_core::is_sensitive(&p.sensitive_paths, f))
                            .collect(),
                        truncated: r.get(5)?,
                        pending: r.get(6)?,
                    })
                },
            )?;
            for pr in rows {
                let pr = pr?;
                if pr.pending || pr.truncated || !pr.files.is_empty() {
                    out.push(pr);
                }
            }
        }
        Ok(out)
    }
}
