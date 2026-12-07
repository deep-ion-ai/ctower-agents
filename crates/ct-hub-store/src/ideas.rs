//! Ideias das Discussions (#128, épico #135), lidas pelo sync do GitHub. A
//! pendente é uma discussion aberta: sai do hub quando fecha no GitHub. A
//! decidida fica como histórico. Não são propostas do gestor: não expiram e
//! não têm work item. Quem escreve no GitHub é o `cthubd`; aqui só fica o
//! resultado de cada passo.

use super::{Hub, HubProject};
use crate::Result;
use ct_core::{ProposalState, TrackerKind};
use ct_gh::ideas::{Ideas, NewIssue};
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

/// Intervalo entre leituras: o GraphQL não tem ETag, e cada uma gasta cota.
const READ_EVERY_MS: i64 = 10 * 60 * 1000;

/// Uma escrita recusada bloqueia as decisões do projeto por este tempo.
const DENIED_MS: i64 = 60 * 60 * 1000;

/// Decididas que a lista traz.
const HISTORY: i64 = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HubIdea {
    pub id: i64,
    pub owner: String,
    pub repo: String,
    /// Número da discussion.
    pub number: i64,
    pub title: String,
    pub url: String,
    /// `None` = conta apagada.
    pub author: Option<String>,
    /// Começo do texto; o texto inteiro vem no `hub.ideas.get`.
    pub excerpt: String,
    pub votes: i64,
    pub comments: i64,
    pub created_at: i64,
    /// `pendente`, `aprovada` ou `rejeitada`.
    pub state: ProposalState,
    /// Issue criada pela aprovação.
    pub issue_number: Option<i64>,
    pub issue_url: Option<String>,
    /// Motivo da rejeição.
    pub decision_note: Option<String>,
    pub decided_at: Option<i64>,
    /// Decidida, mas falta um passo no GitHub: o comentário (aprovada) ou o
    /// fechamento (rejeitada). Repetir a decisão faz só esse passo.
    pub incomplete: bool,
    /// Falha do passo que falta, ou aviso da decisão.
    pub error: Option<String>,
}

/// Situação da leitura das ideias de um projeto.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct IdeaSource {
    pub owner: String,
    pub repo: String,
    /// Por que o hub não pode decidir as ideias; `None` = pode.
    pub blocked: Option<String>,
    /// Falha da última leitura.
    pub error: Option<String>,
}

/// `hub.ideas.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HubIdeas {
    /// As pendentes e as incompletas, das mais votadas para as menos, e
    /// depois as últimas decididas.
    pub ideas: Vec<HubIdea>,
    /// Só os projetos com bloqueio ou falha de leitura.
    pub sources: Vec<IdeaSource>,
}

const SELECT: &str = "SELECT i.id, p.gh_owner, p.gh_repo, i.number, i.title, i.url, i.author,
        i.excerpt, i.votes, i.comments, i.created_at, i.state, i.issue_number, i.issue_url,
        i.decision_note, i.decided_at, i.state <> 'pendente' AND i.done = 0, i.error
     FROM idea i JOIN project p ON p.id = i.project_id AND p.deleted_at IS NULL";

fn row(r: &Row) -> rusqlite::Result<HubIdea> {
    Ok(HubIdea {
        id: r.get(0)?,
        owner: r.get(1)?,
        repo: r.get(2)?,
        number: r.get(3)?,
        title: r.get(4)?,
        url: r.get(5)?,
        author: r.get(6)?,
        excerpt: r.get(7)?,
        votes: r.get(8)?,
        comments: r.get(9)?,
        created_at: r.get(10)?,
        state: crate::parse_col(r, 11)?,
        issue_number: r.get(12)?,
        issue_url: r.get(13)?,
        decision_note: r.get(14)?,
        decided_at: r.get(15)?,
        incomplete: r.get(16)?,
        error: r.get(17)?,
    })
}

impl Hub {
    /// Está na hora de ler as ideias do projeto?
    pub fn ideas_due(&self, project: &HubProject, now: i64) -> Result<bool> {
        if project.tracker.kind() != TrackerKind::Github {
            return Ok(false);
        }
        let read_at: Option<i64> = self
            .conn
            .query_row(
                "SELECT read_at FROM idea_source WHERE project_id = ?1",
                [project.id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(read_at.is_none_or(|t| now - t >= READ_EVERY_MS))
    }

    /// Sync pedido pelo usuário: a próxima leitura é já, e a escrita
    /// recusada deixa de bloquear.
    pub fn refresh_ideas(&self, project_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE idea_source SET read_at = 0, denied = NULL, denied_at = NULL
             WHERE project_id = ?1",
            [project_id],
        )?;
        Ok(())
    }

    /// Grava uma leitura. Devolve se algo mudou na lista.
    pub fn apply_ideas(
        &self,
        project_id: i64,
        read: &std::result::Result<Ideas, String>,
        now: i64,
    ) -> Result<bool> {
        let before = self.ideas(now)?;
        let tx = self.tx()?;
        // A falha mantém o bloqueio da última leitura boa.
        self.conn.execute(
            "INSERT INTO idea_source (project_id, read_at, blocked, error)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (project_id) DO UPDATE SET read_at = excluded.read_at,
               blocked = iif(excluded.error IS NULL, excluded.blocked, blocked),
               error = excluded.error",
            params![
                project_id,
                now,
                read.as_ref().ok().and_then(|i| i.blocked.as_deref()),
                read.as_ref().err()
            ],
        )?;
        if let Ok(ideas) = read {
            for i in &ideas.open {
                self.conn.execute(
                    "INSERT INTO idea (project_id, number, title, url, author, excerpt, votes,
                                       comments, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT (project_id, number) DO UPDATE SET title = excluded.title,
                       url = excluded.url, author = excluded.author, excerpt = excluded.excerpt,
                       votes = excluded.votes, comments = excluded.comments",
                    params![
                        project_id,
                        i.number,
                        i.title,
                        i.url,
                        i.author,
                        i.excerpt,
                        i.votes,
                        i.comments,
                        i.created_at
                    ],
                )?;
                // Rejeitada e reaberta no GitHub: volta a ser decidida.
                if i.reopened {
                    self.conn.execute(
                        "UPDATE idea SET state = 'pendente', decision_note = NULL,
                                decided_at = NULL, done = 0, error = NULL
                         WHERE project_id = ?1 AND number = ?2 AND state = 'rejeitada' AND done = 1",
                        params![project_id, i.number],
                    )?;
                }
            }
            if !ideas.truncated {
                let open: Vec<i64> = ideas.open.iter().map(|i| i.number).collect();
                self.conn.execute(
                    "DELETE FROM idea WHERE project_id = ?1 AND state = 'pendente'
                       AND number NOT IN (SELECT value FROM json_each(?2))",
                    params![
                        project_id,
                        serde_json::to_string(&open).expect("Vec<i64> serializa")
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(self.ideas(now)? != before)
    }

    /// `hub.ideas.list`.
    pub fn ideas(&self, now: i64) -> Result<HubIdeas> {
        let list = |tail: &str, args: &[i64]| -> Result<Vec<HubIdea>> {
            let mut stmt = self.conn.prepare_cached(&format!("{SELECT} {tail}"))?;
            let rows = stmt.query_map(rusqlite::params_from_iter(args), row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        let mut ideas = list(
            "WHERE i.done = 0 ORDER BY i.votes DESC, i.created_at, i.id",
            &[],
        )?;
        ideas.extend(list(
            "WHERE i.done = 1 ORDER BY i.decided_at DESC, i.id DESC LIMIT ?1",
            &[HISTORY],
        )?);
        let mut stmt = self.conn.prepare_cached(
            "SELECT * FROM (
               SELECT p.gh_owner, p.gh_repo,
                      coalesce(s.blocked, iif(s.denied_at > ?1, s.denied, NULL)) AS blocked,
                      s.error AS error
               FROM idea_source s JOIN project p ON p.id = s.project_id AND p.deleted_at IS NULL)
             WHERE blocked IS NOT NULL OR error IS NOT NULL
             ORDER BY gh_owner, gh_repo",
        )?;
        let sources = stmt
            .query_map([now - DENIED_MS], |r| {
                Ok(IdeaSource {
                    owner: r.get(0)?,
                    repo: r.get(1)?,
                    blocked: r.get(2)?,
                    error: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(HubIdeas { ideas, sources })
    }

    /// A ideia e o projeto dela.
    pub fn idea(&self, id: i64) -> Result<Option<(HubIdea, HubProject)>> {
        let Some(idea) = self
            .conn
            .query_row(&format!("{SELECT} WHERE i.id = ?1"), [id], row)
            .optional()?
        else {
            return Ok(None);
        };
        Ok(self
            .find_project(&idea.owner, &idea.repo)?
            .map(|p| (idea, p)))
    }

    /// Por que as ideias do projeto não podem ser decididas agora.
    pub fn ideas_blocked(&self, project: &HubProject, now: i64) -> Result<Option<String>> {
        Ok(self
            .ideas(now)?
            .sources
            .into_iter()
            .find(|s| s.owner == project.gh_owner && s.repo == project.gh_repo)
            .and_then(|s| s.blocked))
    }

    /// O GitHub recusou uma escrita por falta de permissão.
    pub fn deny_ideas(&self, project_id: i64, reason: &str, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE idea_source SET denied = ?2, denied_at = ?3 WHERE project_id = ?1",
            params![project_id, reason, now],
        )?;
        Ok(())
    }

    /// A issue da ideia aprovada foi criada; falta o comentário.
    pub fn idea_approved(&self, id: i64, issue: &NewIssue, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE idea SET state = 'aprovada', issue_number = ?2, issue_url = ?3, decided_at = ?4
             WHERE id = ?1",
            params![id, issue.number, issue.url, now],
        )?;
        Ok(())
    }

    /// O motivo da rejeição foi comentado; falta fechar a discussion.
    pub fn idea_rejected(&self, id: i64, note: &str, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE idea SET state = 'rejeitada', decision_note = ?2, decided_at = ?3
             WHERE id = ?1",
            params![id, note, now],
        )?;
        Ok(())
    }

    /// Resultado do segundo passo: feito ou não, com a falha ou o aviso.
    pub fn idea_finished(&self, id: i64, done: bool, error: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE idea SET done = ?2, error = ?3 WHERE id = ?1",
            params![id, done, error],
        )?;
        Ok(())
    }

    /// A discussion foi fechada ou apagada no GitHub: a pendente sai.
    pub fn drop_idea(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM idea WHERE id = ?1 AND state = 'pendente'",
            [id],
        )?;
        Ok(())
    }
}
