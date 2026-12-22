//! Configuração vinda do hub (spec do hub como plano de controle §4; issue
//! #177): o contrato de `GET /sync/config` e o cache dela no `ledger.db`.
//!
//! O hub monta a resposta com `Hub::env_config` (`ct-hub-store`); o ambiente grava
//! com [`Ledger::apply_hub_config`]. A tabela `project` vira **cache somente
//! leitura**: só o pull escreve nas linhas vindas do hub (`config_rev` não
//! nulo), e gravar o cache **nunca** põe fotografia de projeto no outbox. A
//! única mudança de projeto que sobe é o relato da aplicação
//! ([`Ledger::record_apply`]), que sempre leva `state` e `applied_rev`.

use crate::projects::{row_to_project, COLS, COLS_LEN};
use crate::sync::project_key;
use crate::{ConfigRules, Ledger, LocationState, Project, Result, SyncChange};
use ct_core::docs::project_docs_dir_name;
use ct_core::provider::Connection;
use ct_core::{
    now_ms, ApprovalConfig, AutonomyConfig, DocsConfig, ForgeConfig, SessionTemplates,
    TrackerConfig,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Projeto atribuído ao ambiente, como vem em `GET /sync/config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigProject {
    pub owner: String,
    pub repo: String,
    pub name: String,
    pub base_branch: String,
    pub protected_branches: Vec<String>,
    /// Caminho pedido pelo hub; vazio = `<repos_root>/<repo>` do ambiente.
    pub repo_path: String,
    /// `config_rev` da última mudança do projeto ou da atribuição (o maior
    /// dos dois). O ambiente relata esse valor em `applied_rev`.
    pub rev: i64,
    /// Rastreador e forja (spec do Jira e GitLab §3.5). Ausentes num hub
    /// anterior à #347: GitHub.
    #[serde(default)]
    pub tracker: TrackerConfig,
    #[serde(default)]
    pub forge: ForgeConfig,
    /// Padrão do nome da branch; `None` = o padrão do rastreador.
    #[serde(default)]
    pub branch_pattern: Option<String>,
    /// Linhas de atribuição nas sessões; ausente = ligadas.
    #[serde(default = "attribution_default")]
    pub attribution: bool,
    /// Este ambiente é o de sync do projeto (§5.1): envia o espelho do
    /// rastreador ao hub.
    #[serde(default)]
    pub sync: bool,
    /// Regras do agente vigentes do projeto e dos épicos (issue #357, spec
    /// §10.2). Ausentes num hub anterior: nenhuma.
    #[serde(default, skip_serializing_if = "ConfigRules::is_empty")]
    pub rules: ConfigRules,
    /// Pasta de docs do projeto fora do repositório (#440). Ausente num hub
    /// anterior: desligada.
    #[serde(default)]
    pub docs: DocsConfig,
    /// Templates do prompt inicial do projeto (#166). Ausentes num hub
    /// anterior: nenhum override.
    #[serde(default, skip_serializing_if = "SessionTemplates::is_empty")]
    pub session_templates: SessionTemplates,
    /// Modo autônomo do projeto (#181). Ausente num hub anterior, ou com
    /// o modo nunca configurado: desligado.
    #[serde(default, skip_serializing_if = "AutonomyConfig::is_default")]
    pub autonomy: AutonomyConfig,
    /// Este ambiente é o que roda as sessões autônomas do projeto (o
    /// `autonomy.env_id`, com o modo ligado). Ausente = não é.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub autonomy_runner: bool,
    /// Rótulo de aprovação do projeto (#124). Ausente num hub anterior: o
    /// padrão (rótulo `aprovada`, sem exigir); o padrão não vai no JSON.
    #[serde(default, skip_serializing_if = "ApprovalConfig::is_default")]
    pub approval: ApprovalConfig,
    /// Configuração de release (#204). Ausente num hub anterior:
    /// desligada; o padrão não vai no JSON.
    #[serde(default, skip_serializing_if = "ct_core::ReleaseConfig::is_default")]
    pub release: ct_core::ReleaseConfig,
    /// Nomes anteriores do repositório (`owner/repo`, minúsculas), do mais
    /// recente ao mais antigo (#423): a linha local com um deles é a deste
    /// projeto. Ausentes = o repositório nunca foi trocado.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previous: Vec<String>,
}

fn attribution_default() -> bool {
    true
}

/// Atribuição removida (ou projeto excluído) depois do `since` pedido.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigRemoved {
    pub owner: String,
    pub repo: String,
    pub rev: i64,
}

/// Resposta de `GET /sync/config?since=<rev>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigResponse {
    pub config_rev: i64,
    /// Época da configuração do hub: muda no `cthubd restore`. O ambiente a
    /// devolve no pedido; época diferente = conjunto completo.
    #[serde(default)]
    pub config_epoch: i64,
    /// `false` = `since` igual ao `config_rev` do hub (na mesma época); sem
    /// `projects`.
    pub changed: bool,
    /// Conjunto **completo** atribuído ao ambiente (não só o delta).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<ConfigProject>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<Vec<ConfigRemoved>>,
    /// Conexões (#235) que os projetos de `projects` referenciam. Ausente
    /// num hub anterior, ou `changed: false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connections: Option<Vec<ct_core::provider::Connection>>,
    /// Nomes de **todas** as conexões do hub (#270), sem endereço nem
    /// credencial: a sobrescrita `[connections."nome"]` de uma conexão que
    /// existe, mas sem projeto atribuído a este ambiente, não é órfã.
    /// Ausente com `changed: false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_names: Option<Vec<String>>,
}

/// Work item que o hub deu como `concluido`, em `GET /sync/done`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigDone {
    pub owner: String,
    pub repo: String,
    pub number: i64,
    /// Quando o hub o concluiu (ms).
    pub since: Option<i64>,
}

/// Resposta de `GET /sync/done`: o conjunto **completo** dos projetos
/// atribuídos ao ambiente.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DoneResponse {
    pub items: Vec<ConfigDone>,
}

/// O que um pull mudou no cache (chaves `owner/repo`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConfigApplied {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub unassigned: Vec<String>,
}

impl ConfigApplied {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.updated.is_empty() && self.unassigned.is_empty()
    }
}

impl Ledger {
    pub(crate) fn meta(&self, key: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM ledger_meta WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    fn set_meta(&self, key: &str, value: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ledger_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// `config_rev` do último pull aplicado; `None` = nunca puxou.
    pub fn hub_config_rev(&self) -> Result<Option<i64>> {
        self.meta("config_rev")
    }

    /// Época do hub no último pull aplicado.
    pub fn hub_config_epoch(&self) -> Result<Option<i64>> {
        self.meta("config_epoch")
    }

    /// Quando o último pull respondeu (com ou sem mudança).
    pub fn hub_config_pulled_at(&self) -> Result<Option<i64>> {
        self.meta("config_pulled_at")
    }

    /// Substitui o cache dos work items `concluido` do hub (#298). Itens de
    /// projeto que o ambiente não tem ficam de fora.
    pub fn apply_hub_done(&self, done: &DoneResponse) -> Result<()> {
        self.atomic(|| {
            self.conn.execute("DELETE FROM hub_done", [])?;
            for d in &done.items {
                let Some(p) = self.project_by_key(&project_key(&d.owner, &d.repo))? else {
                    continue;
                };
                self.conn.execute(
                    "INSERT OR REPLACE INTO hub_done (project_id, gh_number, since)
                     VALUES (?1, ?2, ?3)",
                    params![p.id, d.number, d.since],
                )?;
            }
            Ok(())
        })
    }

    /// O hub deu o work item como `concluido`? `Some(since)` = sim, desde
    /// quando (ms) se conhecido.
    pub fn hub_done(&self, project_id: i64, gh_number: i64) -> Result<Option<Option<i64>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT since FROM hub_done WHERE project_id = ?1 AND gh_number = ?2",
                params![project_id, gh_number],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Grava a configuração do hub no cache, numa transação, **sem pôr nada
    /// no outbox**. Com `changed: false`, só registra a hora do pull.
    ///
    /// - cada projeto de `projects` é casado por `owner/repo` (sem
    ///   diferenciar maiúsculas) com qualquer linha, inclusive a legada ou a
    ///   desatribuída, que mantém o `id` local (e o histórico ligado a ela);
    /// - sem linha com esse nome, vale a de um nome anterior (`previous`): o
    ///   repositório foi trocado no hub (#423), e a linha passa ao nome novo
    ///   com o histórico, o outbox pendente e a pasta do clone;
    /// - `resolve` dá o caminho do clone (`repo_path` vazio = padrão do
    ///   ambiente);
    /// - toda linha que não veio em `projects` ganha `unassigned_at` (inclusive
    ///   as legadas que o hub não atribuiu); nada é apagado;
    /// - o caminho efetivo é resolvido de novo em todo pull (mesmo com
    ///   `changed: false`): se ele mudou (ex.: `repos_root` novo), o relato
    ///   local é zerado e a atribuição volta a pendente, para ser reaplicada
    ///   e relatada com o caminho novo.
    pub fn apply_hub_config(
        &self,
        cfg: &ConfigResponse,
        resolve: impl Fn(&ConfigProject) -> String,
    ) -> Result<ConfigApplied> {
        let now = now_ms();
        self.atomic(|| {
            let mut out = ConfigApplied::default();
            self.set_meta("config_pulled_at", now)?;
            let Some(projects) = cfg.projects.as_ref().filter(|_| cfg.changed) else {
                self.relocate(&resolve, &mut out)?;
                return Ok(out);
            };
            let mut assigned: HashSet<String> = HashSet::new();
            for p in projects {
                let key = project_key(&p.owner, &p.repo);
                if !assigned.insert(key.clone()) {
                    continue;
                }
                let protected =
                    serde_json::to_string(&p.protected_branches).expect("Vec<String> serializa");
                let previous = serde_json::to_string(&p.previous).expect("Vec<String> serializa");
                match self.local_project(&key, p)? {
                    Some(cur) => {
                        if cur.gh_owner != p.owner || cur.gh_repo != p.repo {
                            self.move_project(&cur, p)?;
                        }
                        let path = resolve(&self.in_clone_dir(cur.id, p.clone())?);
                        let name = self.free_name(&p.name, &key, Some(cur.id))?;
                        let same = cur.name == name
                            && cur.gh_owner == p.owner
                            && cur.gh_repo == p.repo
                            && cur.repo_path == path
                            && cur.base_branch == p.base_branch
                            && cur.protected_branches == p.protected_branches
                            && cur.config_rev == Some(p.rev)
                            && cur.tracker == p.tracker
                            && cur.forge == p.forge
                            && cur.branch_pattern == p.branch_pattern
                            && cur.attribution == p.attribution
                            && cur.sync_role == p.sync
                            && cur.docs == p.docs
                            && cur.session_templates == p.session_templates
                            && cur.autonomy == p.autonomy
                            && cur.autonomy_runner == p.autonomy_runner
                            && cur.approval == p.approval
                            && cur.release == p.release
                            && cur.unassigned_at.is_none()
                            && self.hub_repo_path(cur.id)?.as_deref() == Some(&p.repo_path)
                            && self.previous_repos(cur.id)? == p.previous;
                        if same {
                            continue;
                        }
                        self.conn.execute(
                            "UPDATE project SET name = ?2, gh_owner = ?3, gh_repo = ?4,
                                    repo_path = ?5, base_branch = ?6, protected_branches = ?7,
                                    config_rev = ?8, unassigned_at = NULL, hub_repo_path = ?9,
                                    previous_repos = ?10
                             WHERE id = ?1",
                            params![
                                cur.id,
                                name,
                                p.owner,
                                p.repo,
                                path,
                                p.base_branch,
                                protected,
                                p.rev,
                                p.repo_path,
                                previous
                            ],
                        )?;
                        self.set_provider(cur.id, p)?;
                        if cur.repo_path != path {
                            self.reset_report(cur.id)?;
                        }
                        // Virou o ambiente de sync (§5.3): manda o espelho
                        // inteiro, sem depender do que o anterior enviou.
                        if p.sync && !cur.sync_role {
                            self.enqueue_issue_mirror(cur.id)?;
                        }
                        out.updated.push(key);
                    }
                    None => {
                        let path = resolve(p);
                        let name = self.free_name(&p.name, &key, None)?;
                        self.conn.execute(
                            "INSERT INTO project (name, gh_owner, gh_repo, repo_path, base_branch,
                                                  protected_branches, created_at, config_rev,
                                                  hub_repo_path, previous_repos)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                            params![
                                name,
                                p.owner,
                                p.repo,
                                path,
                                p.base_branch,
                                protected,
                                now,
                                p.rev,
                                p.repo_path,
                                previous
                            ],
                        )?;
                        self.set_provider(self.conn.last_insert_rowid(), p)?;
                        out.added.push(key);
                    }
                }
            }
            // Regras do agente: o cache inteiro de cada projeto vem de novo
            // em todo pull com mudança (o conjunto é completo).
            for p in projects {
                if let Some(cur) = self.project_by_key(&project_key(&p.owner, &p.repo))? {
                    self.replace_agent_rules(cur.id, &p.rules)?;
                }
            }
            for p in self.list_projects()? {
                let key = project_key(&p.gh_owner, &p.gh_repo);
                if !assigned.contains(&key) {
                    self.replace_agent_rules(p.id, &ConfigRules::default())?;
                    self.conn.execute(
                        "UPDATE project SET unassigned_at = ?2 WHERE id = ?1",
                        params![p.id, now],
                    )?;
                    // Ninguém mais sincroniza o projeto: a última falha ficaria
                    // parada e a Sala de controle a mostraria como "sync atrasado".
                    self.conn
                        .execute("DELETE FROM sync_state WHERE project_id = ?1", [p.id])?;
                    out.unassigned.push(key);
                }
            }
            self.set_meta("config_rev", cfg.config_rev)?;
            self.set_meta("config_epoch", cfg.config_epoch)?;
            self.set_hub_connections(
                cfg.connections.as_deref().unwrap_or_default(),
                cfg.connection_names.as_deref().unwrap_or_default(),
            )?;
            Ok(out)
        })
    }

    /// Conexões do hub do último pull com mudança (`[]` se não havia) e os
    /// nomes de todas as conexões do hub (#270).
    fn set_hub_connections(&self, conns: &[Connection], names: &[String]) -> Result<()> {
        self.conn.execute(
            "INSERT INTO hub_connection_cache (id, json, names) VALUES (1, ?1, ?2)
             ON CONFLICT (id) DO UPDATE SET json = excluded.json, names = excluded.names",
            [
                serde_json::to_string(conns).expect("Vec<Connection> serializa"),
                serde_json::to_string(names).expect("Vec<String> serializa"),
            ],
        )?;
        Ok(())
    }

    /// `true` se o cache já tem as conexões do hub e os nomes de todas
    /// (gravados num pull com mudança). Sem eles, o próximo pull pede o
    /// conjunto completo.
    pub fn hub_connections_cached(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM hub_connection_cache WHERE id = 1 AND names IS NOT NULL",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Avisos das conexões dos projetos já gravados, com as conexões do
    /// último pull com mudança e as sobrescritas `[connections]` do
    /// `config.toml` ([`connection_warnings`]). Roda em todo pull, inclusive
    /// o sem mudança, e depois de editar a sobrescrita: o cadastro não muda,
    /// quem lê a conexão é o runtime (#277).
    pub fn connection_warnings(
        &self,
        overrides: &ct_core::ConnectionOverrides,
    ) -> Result<Vec<String>> {
        let (conns, names) = self.hub_connections()?;
        let rows: Vec<Project> = {
            let mut stmt = self.conn.prepare(&format!(
                "SELECT {COLS} FROM project
                 WHERE config_rev IS NOT NULL AND unassigned_at IS NULL
                 ORDER BY id"
            ))?;
            let rows = stmt.query_map([], row_to_project)?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let cfgs: Vec<ConfigProject> = rows
            .iter()
            .map(|p| config_project_of(p, p.repo_path.clone()))
            .collect();
        Ok(project_warnings(&cfgs, &conns, &names, overrides))
    }

    /// Conexões e nomes do cache (vazios se não há). O ambiente tira daqui a
    /// fonte de credencial de cada conexão (#274).
    pub fn hub_connections(&self) -> Result<(Vec<Connection>, Vec<String>)> {
        let row: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT json, names FROM hub_connection_cache WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((j, n)) => (
                serde_json::from_str(&j).unwrap_or_default(),
                n.and_then(|n| serde_json::from_str(&n).ok())
                    .unwrap_or_default(),
            ),
            None => (Vec::new(), Vec::new()),
        })
    }

    /// Rastreador, forja, padrão de branch, atribuição e papel de sync do
    /// projeto, como vieram do hub.
    fn set_provider(&self, id: i64, p: &ConfigProject) -> Result<()> {
        self.conn.execute(
            "UPDATE project SET tracker_kind = ?2, tracker_config = ?3, forge_kind = ?4,
                    forge_config = ?5, branch_pattern = ?6, attribution = ?7, sync_role = ?8,
                    docs_config = ?9, session_templates = ?10, autonomy_config = ?11,
                    autonomy_runner = ?12, approval_config = ?13, release_config = ?14
             WHERE id = ?1",
            params![
                id,
                p.tracker.kind().as_str(),
                p.tracker.config_json(),
                p.forge.kind().as_str(),
                p.forge.config_json(),
                p.branch_pattern,
                p.attribution,
                p.sync,
                p.docs.config_json(),
                p.session_templates.config_json(),
                p.autonomy.config_json(),
                p.autonomy_runner,
                p.approval.config_json(),
                p.release.config_json()
            ],
        )?;
        Ok(())
    }

    fn hub_repo_path(&self, id: i64) -> Result<Option<String>> {
        Ok(self.conn.query_row(
            "SELECT hub_repo_path FROM project WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?)
    }

    /// Zera o relato local: a atribuição volta a pendente e é reaplicada. A
    /// fotografia no outbox não muda (o hub mantém o relato anterior até o
    /// novo chegar).
    fn reset_report(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE project SET location_state = NULL, location_error = NULL,
                    applied_rev = NULL
             WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    /// Resolve de novo o caminho das atribuições ativas (o `repos_root` ou o
    /// `HOME` podem ter mudado sem mudança no hub).
    fn relocate(
        &self,
        resolve: &impl Fn(&ConfigProject) -> String,
        out: &mut ConfigApplied,
    ) -> Result<()> {
        let rows: Vec<(Project, String)> = {
            let mut stmt = self.conn.prepare(&format!(
                "SELECT {COLS}, hub_repo_path FROM project
                 WHERE config_rev IS NOT NULL AND unassigned_at IS NULL
                   AND hub_repo_path IS NOT NULL
                 ORDER BY id"
            ))?;
            let rows = stmt.query_map([], |r| Ok((row_to_project(r)?, r.get(COLS_LEN)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (p, hub_path) in rows {
            let path = resolve(&self.in_clone_dir(p.id, config_project_of(&p, hub_path))?);
            if path != p.repo_path {
                self.conn.execute(
                    "UPDATE project SET repo_path = ?2 WHERE id = ?1",
                    params![p.id, path],
                )?;
                self.reset_report(p.id)?;
                out.updated.push(project_key(&p.gh_owner, &p.gh_repo));
            }
        }
        Ok(())
    }

    /// Linha local do projeto `p` do hub: a de `key` ou, se ela não existe ou
    /// está desatribuída, a atribuída com um nome anterior (#423). Sem
    /// nenhuma atribuída, a de `key` e depois a de um nome anterior.
    fn local_project(&self, key: &str, p: &ConfigProject) -> Result<Option<Project>> {
        let mut found = self.project_by_key(key)?;
        for prev in &p.previous {
            if found.as_ref().is_some_and(|f| f.unassigned_at.is_none()) {
                break;
            }
            if let Some(old) = self.project_by_key(prev)? {
                if found.is_none() || old.unassigned_at.is_none() {
                    found = Some(old);
                }
            }
        }
        Ok(found)
    }

    /// O repositório de `cur` foi trocado no hub (#423). Quem chama grava o
    /// nome novo; aqui vai o que é guardado por `owner/repo`: a pasta do
    /// clone fica a de antes, o outbox pendente passa ao nome novo, os
    /// arquivos compartilhados seguem a pasta de docs e os ETags saem.
    fn move_project(&self, cur: &Project, p: &ConfigProject) -> Result<()> {
        if cur.config_rev.is_some() && cur.gh_repo != p.repo {
            self.conn.execute(
                "UPDATE project SET clone_dir = coalesce(clone_dir, gh_repo) WHERE id = ?1",
                [cur.id],
            )?;
        }
        let from = project_key(&cur.gh_owner, &cur.gh_repo);
        let pending: Vec<(i64, String)> = {
            let mut stmt = self.conn.prepare("SELECT seq, payload FROM sync_outbox")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (seq, payload) in pending {
            let Ok(mut change) = serde_json::from_str::<SyncChange>(&payload) else {
                continue;
            };
            if change.move_repo(&from, &p.owner, &p.repo) {
                self.conn.execute(
                    "UPDATE sync_outbox SET key = ?2, payload = ?3 WHERE seq = ?1",
                    params![
                        seq,
                        change.key(),
                        serde_json::to_string(&change).expect("SyncChange serializa")
                    ],
                )?;
            }
        }
        self.conn.execute(
            "UPDATE OR IGNORE shared_file SET path = replace(path, ?2, ?3)
             WHERE session_id IN (SELECT s.id FROM session s
                                  JOIN work_item w ON w.id = s.work_item_id
                                  WHERE w.project_id = ?1)",
            params![
                cur.id,
                format!("/{}/", project_docs_dir_name(&cur.gh_owner, &cur.gh_repo)),
                format!("/{}/", project_docs_dir_name(&p.owner, &p.repo))
            ],
        )?;
        self.delete_etags(&format!("/repos/{}/{}/", cur.gh_owner, cur.gh_repo))
    }

    /// `p` com o `repo` da pasta em que o projeto local foi clonado, para o
    /// caminho padrão (`<repos_root>/<repo>`) não mudar com o nome (#423).
    fn in_clone_dir(&self, id: i64, p: ConfigProject) -> Result<ConfigProject> {
        let dir: Option<String> =
            self.conn
                .query_row("SELECT clone_dir FROM project WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?;
        Ok(match dir {
            Some(repo) => ConfigProject { repo, ..p },
            None => p,
        })
    }

    /// Nomes anteriores do repositório do projeto (`owner/repo`, minúsculas),
    /// como vieram do hub (#423).
    pub fn previous_repos(&self, project_id: i64) -> Result<Vec<String>> {
        Ok(self.conn.query_row(
            "SELECT previous_repos FROM project WHERE id = ?1",
            [project_id],
            |r| crate::json_col(r, 0),
        )?)
    }

    /// Linha do projeto por `owner/repo`. Com mais de uma (duplicadas
    /// legadas, ou a desatribuída que já tinha o nome novo de um repositório
    /// trocado, #423), a atribuída e depois a de menor `id`.
    fn project_by_key(&self, key: &str) -> Result<Option<Project>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {COLS} FROM project
                     WHERE lower(gh_owner || '/' || gh_repo) = ?1
                     ORDER BY unassigned_at IS NOT NULL, id LIMIT 1"
                ),
                [key],
                row_to_project,
            )
            .optional()?)
    }

    /// `name` é único no `ledger.db`; no hub, não. Em caso de colisão com
    /// outra linha, usa `name (owner/repo)`.
    fn free_name(&self, name: &str, key: &str, id: Option<i64>) -> Result<String> {
        let taken = |n: &str| -> Result<bool> {
            Ok(self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM project WHERE name = ?1 AND id IS NOT ?2)",
                params![n, id],
                |r| r.get(0),
            )?)
        };
        if !taken(name)? {
            return Ok(name.to_string());
        }
        Ok(format!("{name} ({key})"))
    }

    /// Projetos do hub atribuídos cuja atribuição falta aplicar: nunca
    /// aplicada, aplicada numa revisão anterior ou com erro (tentada de novo
    /// a cada pull).
    pub fn pending_applies(&self) -> Result<Vec<Project>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLS} FROM project
             WHERE config_rev IS NOT NULL AND unassigned_at IS NULL
               AND (applied_rev IS NULL OR applied_rev < config_rev
                    OR location_state IS NOT 'ok')
             ORDER BY id"
        ))?;
        let rows = stmt.query_map([], row_to_project)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Grava o resultado da aplicação da atribuição `rev` e, se ele mudou,
    /// põe no outbox o relato ao hub (`project_location` com `state`,
    /// `error` e `applied_rev`). Devolve se enfileirou.
    pub fn record_apply(
        &self,
        project_id: i64,
        rev: i64,
        state: LocationState,
        error: Option<&str>,
    ) -> Result<bool> {
        self.atomic(|| {
            let changed = self.conn.execute(
                "UPDATE project SET location_state = ?2, location_error = ?3, applied_rev = ?4
                 WHERE id = ?1 AND config_rev IS NOT NULL
                   AND (location_state IS NOT ?2 OR location_error IS NOT ?3
                        OR applied_rev IS NOT ?4)",
                params![project_id, state.as_str(), error, rev],
            )?;
            if changed > 0 {
                self.enqueue_project(project_id)?;
            }
            Ok(changed > 0)
        })
    }

    /// Grava o relato da branch de integração do modo autônomo (#181) e,
    /// se ele mudou (fora o horário), põe a fotografia do projeto no outbox
    /// para o hub mostrar o estado (o aviso de conflito). Devolve se
    /// enfileirou.
    pub fn record_autonomy_report(
        &self,
        project_id: i64,
        report: &ct_core::AutonomyReport,
    ) -> Result<bool> {
        self.atomic(|| {
            let cur = self.get_project(project_id)?.autonomy_report;
            let same = cur.as_ref().is_some_and(|c| {
                let mut c = c.clone();
                c.at = report.at;
                &c == report
            });
            let json = serde_json::to_string(report).expect("AutonomyReport serializa");
            self.conn.execute(
                "UPDATE project SET autonomy_report = ?2 WHERE id = ?1",
                params![project_id, json],
            )?;
            if !same {
                self.enqueue_project(project_id)?;
            }
            Ok(!same)
        })
    }
}

/// `ConfigProject` que a linha do cache representa, com o caminho dado.
fn config_project_of(p: &Project, repo_path: String) -> ConfigProject {
    ConfigProject {
        owner: p.gh_owner.clone(),
        repo: p.gh_repo.clone(),
        name: p.name.clone(),
        base_branch: p.base_branch.clone(),
        protected_branches: p.protected_branches.clone(),
        repo_path,
        rev: p.config_rev.unwrap_or_default(),
        tracker: p.tracker.clone(),
        forge: p.forge.clone(),
        branch_pattern: p.branch_pattern.clone(),
        attribution: p.attribution,
        sync: p.sync_role,
        rules: Default::default(),
        docs: p.docs.clone(),
        session_templates: p.session_templates.clone(),
        autonomy: p.autonomy.clone(),
        autonomy_runner: p.autonomy_runner,
        approval: p.approval.clone(),
        release: p.release.clone(),
        previous: Vec::new(),
    }
}

/// Avisos das conexões da configuração que chegou do hub (#237, #277):
/// projeto Jira/GitLab sem conexão, conexão ausente da configuração, fonte
/// sem comando para o prefixo da sessão neste ambiente (com a sobrescrita
/// `[connections]`, se houver) e sobrescrita órfã. Nada é gravado no
/// cadastro: o runtime lê a conexão (`SharedCredentials::resolve`).
pub fn connection_warnings(
    cfg: &ConfigResponse,
    overrides: &ct_core::ConnectionOverrides,
) -> Vec<String> {
    let conns = cfg.connections.clone().unwrap_or_default();
    let names = cfg.connection_names.clone().unwrap_or_default();
    project_warnings(
        cfg.projects.as_deref().unwrap_or_default(),
        &conns,
        &names,
        overrides,
    )
}

/// Núcleo de [`connection_warnings`]: as conexões são `conns`, e `names`
/// são os nomes de todas as conexões do hub. Avisa também as sobrescritas
/// cujo nome não existe no hub (chave antiga, depois de renomear a conexão,
/// ou conexão apagada): o ambiente volta à fonte da conexão sem
/// sobrescrita, e o aviso é o único sinal. A sobrescrita de uma conexão que
/// existe, mas que nenhum projeto atribuído a este ambiente usa, não é órfã
/// (#270): fica guardada para quando um projeto chegar.
fn project_warnings(
    projects: &[ConfigProject],
    conns: &[Connection],
    names: &[String],
    overrides: &ct_core::ConnectionOverrides,
) -> Vec<String> {
    use ct_core::provider::{self, ConnectionGap};
    let mut warnings = Vec::new();
    for key in overrides.0.keys() {
        if !conns.iter().any(|c| &c.name == key) && !names.contains(key) {
            warnings.push(format!(
                "conexões: [connections.\"{key}\"] não casa com nenhuma conexão do hub \
                 (renomeada ou apagada?); a sobrescrita não vale"
            ));
        }
    }
    for p in projects {
        let key = format!("{}/{}", p.owner, p.repo);
        let (_, gaps) =
            provider::resolve_connections(&p.tracker, &p.forge, conns, |c| overrides.source(c));
        for gap in gaps {
            warnings.push(match gap {
                ConnectionGap::NoCredential { name, .. } => {
                    format!("{key}: a conexão {name} não tem comando de credencial neste ambiente")
                }
                ConnectionGap::Missing { kind, id } => format!(
                    "{key}: conexão {id} do {} ausente na configuração do hub",
                    provider::descriptor(kind).label()
                ),
                ConnectionGap::Unlinked { kind } => format!(
                    "{key}: o projeto não tem conexão do {} no hub (Hub › Projetos); \
                     sync e sessões ficam sem endereço e credencial",
                    provider::descriptor(kind).label()
                ),
            });
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::ledger_with_project;
    use crate::{LedgerError, ProjectPatch};

    fn cp(repo: &str, rev: i64) -> ConfigProject {
        ConfigProject {
            docs: Default::default(),
            session_templates: Default::default(),
            autonomy: Default::default(),
            autonomy_runner: false,
            approval: Default::default(),
            release: Default::default(),
            previous: Vec::new(),
            owner: "deep-ion-ai".into(),
            repo: repo.into(),
            name: repo.into(),
            base_branch: "develop".into(),
            protected_branches: vec!["develop".into(), "main".into()],
            repo_path: String::new(),
            rev,
            tracker: TrackerConfig::Github(Default::default()),
            forge: ForgeConfig::Github(Default::default()),
            branch_pattern: None,
            attribution: true,
            sync: false,
            rules: Default::default(),
        }
    }

    fn resp(rev: i64, projects: Vec<ConfigProject>) -> ConfigResponse {
        ConfigResponse {
            connections: None,
            connection_names: None,
            config_rev: rev,
            config_epoch: 7,
            changed: true,
            projects: Some(projects),
            removed: Some(vec![]),
        }
    }

    fn path(p: &ConfigProject) -> String {
        if p.repo_path.is_empty() {
            format!("/r/{}", p.repo)
        } else {
            p.repo_path.clone()
        }
    }

    fn projetos_no_outbox(l: &Ledger) -> Vec<crate::ProjectChange> {
        l.outbox_pending(1000)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.change {
                SyncChange::Project(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    /// #423: a linha local segue o repositório trocado no hub com o `id`, a
    /// pasta do clone e o outbox pendente.
    #[test]
    fn repositorio_trocado_mantem_a_linha_o_clone_e_o_outbox() {
        let l = Ledger::open_in_memory().unwrap();
        l.apply_hub_config(&resp(1, vec![cp("demo", 1)]), path)
            .unwrap();
        let id = l.list_projects().unwrap()[0].id;
        l.record_apply(id, 1, LocationState::Ok, None).unwrap();
        let wi = l
            .ensure_work_item(id, 7, ct_core::WorkItemKind::Issue)
            .unwrap();
        assert!(!l.outbox_pending(100).unwrap().is_empty());

        let mut novo = cp("novo", 2);
        novo.owner = "acme".into();
        novo.previous = vec!["deep-ion-ai/demo".into()];
        let r = l
            .apply_hub_config(&resp(2, vec![novo.clone()]), path)
            .unwrap();
        assert_eq!(r.updated, vec!["acme/novo"]);
        assert!(r.added.is_empty() && r.unassigned.is_empty(), "{r:?}");
        let p = l.get_project(id).unwrap();
        assert_eq!(
            (p.gh_owner.as_str(), p.gh_repo.as_str(), &*p.repo_path),
            ("acme", "novo", "/r/demo")
        );
        assert_eq!(l.get_work_item(wi.id).unwrap().project_id, id);
        assert_eq!(l.previous_repos(id).unwrap(), ["deep-ion-ai/demo"]);
        assert_eq!(l.pending_applies().unwrap().len(), 1, "confere o origin");
        for mut e in l.outbox_pending(100).unwrap() {
            assert!(
                !e.change.move_repo("deep-ion-ai/demo", "x", "y"),
                "{:?}",
                e.change
            );
        }

        // O mesmo pull de novo e o pull sem mudança não mexem no caminho.
        let r = l.apply_hub_config(&resp(2, vec![novo]), path).unwrap();
        assert!(r.is_empty(), "{r:?}");
        let mut igual = resp(2, vec![]);
        igual.changed = false;
        igual.projects = None;
        assert!(l.apply_hub_config(&igual, path).unwrap().is_empty());
        assert_eq!(l.get_project(id).unwrap().repo_path, "/r/demo");
    }

    /// #423: com uma linha desatribuída que já tinha o nome novo, vale a
    /// atribuída (a do histórico).
    #[test]
    fn repositorio_trocado_prefere_a_linha_atribuida() {
        let l = Ledger::open_in_memory().unwrap();
        l.apply_hub_config(&resp(1, vec![cp("novo", 1)]), path)
            .unwrap();
        l.apply_hub_config(&resp(2, vec![cp("demo", 2)]), path)
            .unwrap();
        let id = l.list_projects().unwrap()[0].id;
        let mut novo = cp("novo", 3);
        novo.previous = vec!["deep-ion-ai/demo".into()];
        for rev in [3, 4] {
            novo.rev = rev;
            l.apply_hub_config(&resp(rev, vec![novo.clone()]), path)
                .unwrap();
            let ps = l.list_projects().unwrap();
            assert_eq!(ps.len(), 1);
            assert_eq!((ps[0].id, &*ps[0].repo_path), (id, "/r/demo"));
        }
    }

    #[test]
    fn cache_casa_legado_e_desatribui_o_resto_sem_outbox() {
        let (l, legado) = ledger_with_project();
        l.outbox_ack(i64::MAX).unwrap();
        assert_eq!(l.hub_config_rev().unwrap(), None);

        let mut demo = cp("Demo", 5);
        demo.repo_path = "/x/demo".into();
        let r = l
            .apply_hub_config(&resp(6, vec![demo, cp("novo", 6)]), path)
            .unwrap();
        assert_eq!(r.added, vec!["deep-ion-ai/novo"]);
        assert_eq!(r.updated, vec!["deep-ion-ai/demo"]);
        assert!(r.unassigned.is_empty());
        // O legado mantém o id local e vira cache do hub.
        let p = l.get_project(legado.id).unwrap();
        assert_eq!((p.config_rev, p.repo_path.as_str()), (Some(5), "/x/demo"));
        assert_eq!(p.gh_repo, "Demo");
        assert_eq!(l.hub_config_rev().unwrap(), Some(6));
        assert!(l.hub_config_pulled_at().unwrap().is_some());
        // Gravar o cache não gera fotografia de projeto no outbox.
        assert!(projetos_no_outbox(&l).is_empty());
        assert_eq!(l.pending_applies().unwrap().len(), 2);

        l.record_sync_error(legado.id, "falha de rede").unwrap();

        // Remoção pela ausência em `projects`: sai da lista, a linha fica.
        let r = l
            .apply_hub_config(&resp(7, vec![cp("novo", 6)]), path)
            .unwrap();
        assert_eq!(r.unassigned, vec!["deep-ion-ai/demo"]);
        assert!(r.updated.is_empty() && r.added.is_empty());
        let nomes: Vec<_> = l
            .list_projects()
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(nomes, vec!["novo"]);
        let fora = l.list_unassigned_projects().unwrap();
        assert_eq!(fora.len(), 1);
        assert!(fora[0].unassigned_at.is_some());
        assert!(!l.project_active(legado.id).unwrap());
        assert!(
            l.sync_state(legado.id).unwrap().is_none(),
            "sem sync_state de projeto fora do hub"
        );
        assert!(projetos_no_outbox(&l).is_empty());

        // `changed: false`: só a hora do pull.
        let sem = ConfigResponse {
            connections: None,
            connection_names: None,
            config_rev: 7,
            config_epoch: 7,
            changed: false,
            projects: None,
            removed: None,
        };
        assert!(l.apply_hub_config(&sem, path).unwrap().is_empty());
        assert_eq!(l.list_projects().unwrap().len(), 1);

        // Reatribuído: volta com o mesmo id.
        l.apply_hub_config(&resp(8, vec![cp("demo", 8), cp("novo", 6)]), path)
            .unwrap();
        let p = l.get_project(legado.id).unwrap();
        assert_eq!((p.unassigned_at, p.config_rev), (None, Some(8)));
    }

    #[test]
    fn legado_nao_atribuido_vira_projeto_fora_do_hub() {
        let (l, legado) = ledger_with_project();
        l.apply_hub_config(&resp(1, vec![]), path).unwrap();
        assert!(l.list_projects().unwrap().is_empty());
        let fora = l.list_unassigned_projects().unwrap();
        assert_eq!((fora[0].id, fora[0].config_rev), (legado.id, None));
    }

    #[test]
    fn relato_leva_applied_rev_e_toda_fotografia_repete_o_relato() {
        let (l, legado) = ledger_with_project();
        l.apply_hub_config(&resp(3, vec![cp("demo", 3)]), path)
            .unwrap();
        l.outbox_ack(i64::MAX).unwrap();

        // Erro: relatado com `applied_rev`.
        assert!(l
            .record_apply(legado.id, 3, LocationState::Error, Some("clone falhou"))
            .unwrap());
        let ps = projetos_no_outbox(&l);
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].state, Some(LocationState::Error));
        assert_eq!(ps[0].error.as_deref(), Some("clone falhou"));
        assert_eq!(ps[0].applied_rev, Some(3));
        // O mesmo erro de novo não reenfileira; e continua pendente (tenta de novo).
        assert!(!l
            .record_apply(legado.id, 3, LocationState::Error, Some("clone falhou"))
            .unwrap());
        assert_eq!(l.pending_applies().unwrap().len(), 1);

        assert!(l
            .record_apply(legado.id, 3, LocationState::Ok, None)
            .unwrap());
        assert!(l.pending_applies().unwrap().is_empty());
        l.outbox_ack(i64::MAX).unwrap();

        // Pulls repetidos, iguais: nada muda, nada no outbox.
        for _ in 0..3 {
            let r = l
                .apply_hub_config(&resp(3, vec![cp("demo", 3)]), path)
                .unwrap();
            assert!(r.is_empty(), "{r:?}");
        }
        assert!(projetos_no_outbox(&l).is_empty());

        // Qualquer outra fotografia do projeto (resync) leva o relato.
        l.enqueue_all().unwrap();
        let ps = projetos_no_outbox(&l);
        assert_eq!(ps.len(), 1);
        assert_eq!(
            (ps[0].state, ps[0].applied_rev),
            (Some(LocationState::Ok), Some(3))
        );

        // Mudança no hub: pendente até aplicar o `rev` novo.
        let mut novo = cp("demo", 4);
        novo.base_branch = "main".into();
        l.apply_hub_config(&resp(4, vec![novo]), path).unwrap();
        let p = l.get_project(legado.id).unwrap();
        assert_eq!(p.base_branch, "main");
        assert_eq!(l.pending_applies().unwrap().len(), 1);
    }

    #[test]
    fn cache_do_hub_e_somente_leitura() {
        let (l, legado) = ledger_with_project();
        l.apply_hub_config(&resp(1, vec![cp("demo", 1)]), path)
            .unwrap();
        let patch = ProjectPatch {
            base_branch: Some("x".into()),
            ..Default::default()
        };
        let err = l.update_project(legado.id, &patch).unwrap_err();
        assert!(matches!(err, LedgerError::Conflict(_)), "{err}");
        assert_eq!(l.get_project(legado.id).unwrap().base_branch, "develop");
    }

    #[test]
    fn nome_repetido_no_hub_ganha_sufixo() {
        let (l, _) = ledger_with_project();
        let mut outro = cp("outro", 2);
        outro.name = "demo".into();
        l.apply_hub_config(&resp(2, vec![cp("demo", 1), outro]), path)
            .unwrap();
        let mut nomes: Vec<_> = l
            .list_projects()
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        nomes.sort();
        assert_eq!(nomes, vec!["demo", "demo (deep-ion-ai/outro)"]);
    }

    #[test]
    fn resposta_sem_mudanca_serializa_so_o_rev() {
        let v = serde_json::to_value(ConfigResponse {
            connections: None,
            connection_names: None,
            config_rev: 4,
            config_epoch: 9,
            changed: false,
            projects: None,
            removed: None,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "config_rev": 4, "config_epoch": 9, "changed": false })
        );
    }

    /// `repos_root` mudou no ambiente (sem mudança no hub): o caminho é
    /// resolvido de novo e a atribuição volta a pendente, para reclonar ou
    /// validar e relatar o caminho novo.
    #[test]
    fn caminho_efetivo_novo_volta_a_pendente() {
        let (l, legado) = ledger_with_project();
        l.apply_hub_config(&resp(3, vec![cp("demo", 3)]), path)
            .unwrap();
        assert_eq!(l.get_project(legado.id).unwrap().repo_path, "/r/demo");
        l.record_apply(legado.id, 3, LocationState::Ok, None)
            .unwrap();
        l.outbox_ack(i64::MAX).unwrap();
        assert!(l.pending_applies().unwrap().is_empty());

        let outro_root = |p: &ConfigProject| format!("/novo/{}", p.repo);
        // Pull sem mudança no hub, com outra raiz.
        let sem = ConfigResponse {
            connections: None,
            connection_names: None,
            config_rev: 3,
            config_epoch: 7,
            changed: false,
            projects: None,
            removed: None,
        };
        let r = l.apply_hub_config(&sem, outro_root).unwrap();
        assert_eq!(r.updated, vec!["deep-ion-ai/demo"]);
        let p = l.get_project(legado.id).unwrap();
        assert_eq!(p.repo_path, "/novo/demo");
        assert_eq!((p.location_state, p.applied_rev), (None, None));
        let pend = l.pending_applies().unwrap();
        assert_eq!(pend.len(), 1);
        // Nada no outbox até a reaplicação relatar.
        assert!(projetos_no_outbox(&l).is_empty());
        assert!(l
            .record_apply(legado.id, 3, LocationState::Ok, None)
            .unwrap());
        let ps = projetos_no_outbox(&l);
        assert_eq!(
            (ps[0].repo_path.as_str(), ps[0].applied_rev),
            ("/novo/demo", Some(3))
        );
        // Estável: o mesmo pull de novo não muda nada.
        assert!(l.apply_hub_config(&sem, outro_root).unwrap().is_empty());

        // Também com `changed: true` (conjunto completo).
        let r = l
            .apply_hub_config(&resp(3, vec![cp("demo", 3)]), path)
            .unwrap();
        assert_eq!(r.updated, vec!["deep-ion-ai/demo"]);
        assert_eq!(l.get_project(legado.id).unwrap().applied_rev, None);
        assert_eq!(l.hub_config_epoch().unwrap(), Some(7));
    }

    /// Projeto Jira + GitLab (#347): rastreador, forja, padrão de branch,
    /// atribuição e papel de sync vêm do pull e mudam com ele; um hub
    /// anterior (sem os campos) dá GitHub.
    #[test]
    fn pull_traz_rastreador_e_forja() {
        let l = Ledger::open_in_memory().unwrap();
        let jira = TrackerConfig::Jira(ct_core::JiraConfig {
            project_key: "PROJ".into(),
            connection: Some(1),
            ..Default::default()
        });
        let forge = ForgeConfig::Gitlab(ct_core::GitlabConfig {
            path: "grupo/projeto/app".into(),
            connection: Some(2),
            ..Default::default()
        });
        let mut p = ConfigProject {
            owner: "grupo/projeto".into(),
            tracker: jira.clone(),
            forge: forge.clone(),
            branch_pattern: Some("{key}".into()),
            attribution: false,
            sync: true,
            rules: Default::default(),
            ..cp("app", 1)
        };
        l.apply_hub_config(&resp(1, vec![p.clone()]), path).unwrap();
        let got = &l.list_projects().unwrap()[0];
        assert_eq!((&got.tracker, &got.forge), (&jira, &forge));
        assert_eq!(got.branch_pattern.as_deref(), Some("{key}"));
        assert_eq!(got.effective_branch_pattern(), "{key}");
        assert!(!got.attribution && got.sync_role);
        assert_eq!(got.item_ref(5450), "PROJ-5450");
        assert_eq!(
            (got.gh_owner.as_str(), got.gh_repo.as_str()),
            ("grupo/projeto", "app")
        );

        // Mudança só do papel de sync: a linha é atualizada.
        p.sync = false;
        let r = l.apply_hub_config(&resp(2, vec![p.clone()]), path).unwrap();
        assert_eq!(r.updated, vec!["grupo/projeto/app"]);
        assert!(!l.list_projects().unwrap()[0].sync_role);

        // Voltar a ser o ambiente de sync (#349) enfileira o espelho inteiro
        // do cache, que fora do papel não ia ao hub.
        let issue = crate::IssueRow {
            gh_number: 5450,
            title: "Portar o plugin".into(),
            state: "open".into(),
            labels: vec![],
            parent_number: None,
            has_sub_issues: false,
            url: "https://jira.example.com/browse/PROJ-5450".into(),
            updated_at: 1,
            ..Default::default()
        };
        let snap = crate::GithubSnapshot {
            project_id: got.id,
            issues: vec![issue.clone()],
            ..Default::default()
        };
        assert_eq!(l.apply_github(&snap).unwrap().mirrored, 0);
        l.outbox_ack(i64::MAX).unwrap();
        p.sync = true;
        l.apply_hub_config(&resp(3, vec![p.clone()]), path).unwrap();
        let out = l.outbox_pending(10).unwrap();
        assert!(
            out.iter().any(|e| matches!(&e.change,
                crate::SyncChange::IssueMirror(m) if m.issue == issue)),
            "{out:?}"
        );

        // Hub anterior à #347: sem os campos novos, o projeto é GitHub.
        let v = serde_json::json!({
            "owner": "deep-ion-ai", "repo": "demo", "name": "demo", "base_branch": "develop",
            "protected_branches": [], "repo_path": "", "rev": 3
        });
        let antigo: ConfigProject = serde_json::from_value(v).unwrap();
        assert_eq!(antigo.tracker, TrackerConfig::Github(Default::default()));
        assert_eq!(antigo.forge, ForgeConfig::Github(Default::default()));
        assert!(antigo.attribution && !antigo.sync && antigo.branch_pattern.is_none());
        l.apply_hub_config(&resp(4, vec![antigo]), path).unwrap();
        let demo = &l.list_projects().unwrap()[0];
        assert_eq!(demo.tracker, TrackerConfig::Github(Default::default()));
        assert_eq!(demo.effective_branch_pattern(), "{prefix}/{n}-{slug}");
        assert_eq!(demo.item_ref(7), "deep-ion-ai/demo#7");
    }

    /// Projeto GitLab + GitLab (épico #460): o rastreador vem do pull, é
    /// gravado no ledger e volta igual, com as referências do GitLab.
    #[test]
    fn pull_traz_rastreador_gitlab() {
        let l = Ledger::open_in_memory().unwrap();
        let tracker = TrackerConfig::Gitlab(ct_core::GitlabTrackerConfig {
            path: "grupo/projeto/app".into(),
            epic_label: "épico".into(),
            label_map: ct_core::default_label_map(),
            labels: vec!["time-a".into()],
            milestone: "v1.0".into(),
            max_issues: 200,
            connection: Some(2),
        });
        let forge = ForgeConfig::Gitlab(ct_core::GitlabConfig {
            path: "grupo/projeto/app".into(),
            connection: Some(2),
            ..Default::default()
        });
        let p = ConfigProject {
            owner: "grupo/projeto".into(),
            tracker: tracker.clone(),
            forge: forge.clone(),
            sync: true,
            rules: Default::default(),
            ..cp("app", 1)
        };
        // Pelo fio, como o hub manda.
        let p: ConfigProject = serde_json::from_value(serde_json::to_value(&p).unwrap()).unwrap();
        l.apply_hub_config(&resp(1, vec![p]), path).unwrap();
        let got = &l.list_projects().unwrap()[0];
        assert_eq!((&got.tracker, &got.forge), (&tracker, &forge));
        assert!(got.sync_role);
        assert_eq!(got.item_ref(12), "grupo/projeto/app#12");
        assert_eq!(got.effective_branch_pattern(), "{prefix}/{n}-{slug}");
        let kind: String = l
            .conn
            .query_row(
                "SELECT tracker_kind FROM project WHERE id = ?1",
                [got.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kind, "gitlab");
    }

    /// Templates do prompt inicial (#166): vêm no pull e mudam com ele
    /// (inclusive voltando ao global); um hub anterior (sem o campo) dá
    /// nenhum override, e o JSON sem override não leva o campo.
    #[test]
    fn pull_com_e_sem_templates_de_sessao() {
        let l = Ledger::open_in_memory().unwrap();
        let t = SessionTemplates {
            issue: "Issue {{key}}".into(),
            ..Default::default()
        };
        let p = ConfigProject {
            session_templates: t.clone(),
            ..cp("demo", 1)
        };
        l.apply_hub_config(&resp(1, vec![p.clone()]), path).unwrap();
        assert_eq!(l.list_projects().unwrap()[0].session_templates, t);
        assert_eq!(
            serde_json::to_value(&p).unwrap()["session_templates"]["issue"],
            "Issue {{key}}"
        );

        // Voltou ao global no hub.
        let p2 = ConfigProject {
            session_templates: SessionTemplates::default(),
            autonomy: Default::default(),
            autonomy_runner: false,
            rev: 2,
            ..p.clone()
        };
        let r = l
            .apply_hub_config(&resp(2, vec![p2.clone()]), path)
            .unwrap();
        assert_eq!(r.updated, vec!["deep-ion-ai/demo"]);
        assert!(l.list_projects().unwrap()[0].session_templates.is_empty());
        assert!(serde_json::to_value(&p2)
            .unwrap()
            .get("session_templates")
            .is_none());

        // Hub anterior à #166: sem o campo.
        let v = serde_json::json!({
            "owner": "deep-ion-ai", "repo": "demo", "name": "demo", "base_branch": "develop",
            "protected_branches": [], "repo_path": "", "rev": 3
        });
        let antigo: ConfigProject = serde_json::from_value(v).unwrap();
        assert!(antigo.session_templates.is_empty());
    }

    /// Docs do projeto (#440): vêm no pull e mudam com ele; um hub anterior
    /// (sem o campo) dá docs desligados.
    #[test]
    fn pull_com_e_sem_docs() {
        let l = Ledger::open_in_memory().unwrap();
        let docs = DocsConfig {
            enabled: true,
            project_dirs: vec!["analises".into()],
            epic_dirs: vec!["prompts".into()],
        };
        let p = ConfigProject {
            docs: docs.clone(),
            ..cp("demo", 1)
        };
        l.apply_hub_config(&resp(1, vec![p.clone()]), path).unwrap();
        assert_eq!(l.list_projects().unwrap()[0].docs, docs);

        // Só o modelo mudou: a linha é atualizada.
        let p2 = ConfigProject {
            docs: DocsConfig {
                epic_dirs: vec!["prompts".into(), "evidencias".into()],
                ..docs.clone()
            },
            rev: 2,
            ..p.clone()
        };
        let r = l
            .apply_hub_config(&resp(2, vec![p2.clone()]), path)
            .unwrap();
        assert_eq!(r.updated, vec!["deep-ion-ai/demo"]);
        assert_eq!(l.list_projects().unwrap()[0].docs, p2.docs);

        // Hub anterior à #440: sem `docs`, desligado.
        let v = serde_json::json!({
            "owner": "deep-ion-ai", "repo": "demo", "name": "demo", "base_branch": "develop",
            "protected_branches": [], "repo_path": "", "rev": 3
        });
        let antigo: ConfigProject = serde_json::from_value(v).unwrap();
        assert_eq!(antigo.docs, DocsConfig::default());
        l.apply_hub_config(&resp(3, vec![antigo]), path).unwrap();
        assert!(!l.list_projects().unwrap()[0].docs.enabled);
        // E o JSON de hoje leva o campo.
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["docs"]["project_dirs"][0], "analises");
    }

    /// Rótulo de aprovação (#124): vem no pull e muda com ele; um hub
    /// anterior (sem o campo) dá o padrão, sem exigir, e o padrão não vai no
    /// JSON. Com a exigência ligada, a sessão do épico não começa a
    /// sub-issue sem o rótulo dela (`ledger_start_sub_issue`).
    #[test]
    fn pull_com_e_sem_rotulo_de_aprovacao() {
        let l = Ledger::open_in_memory().unwrap();
        let exige = ApprovalConfig {
            label: "aprovada".into(),
            required: true,
        };
        let p = ConfigProject {
            approval: exige.clone(),
            ..cp("acme-web", 1)
        };
        l.apply_hub_config(&resp(1, vec![p.clone()]), path).unwrap();
        let pid = l.list_projects().unwrap()[0].id;
        assert_eq!(l.get_project(pid).unwrap().approval, exige);
        assert_eq!(
            serde_json::to_value(&p).unwrap()["approval"]["required"],
            true
        );

        // Sub-issue sem o rótulo: a sessão do épico não a começa.
        let issue = |n: i64, parent: Option<i64>, labels: &[&str]| crate::IssueRow {
            gh_number: n,
            title: format!("ACME-{n}"),
            state: "open".into(),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            parent_number: parent,
            has_sub_issues: parent.is_none(),
            ..Default::default()
        };
        l.apply_github(&crate::GithubSnapshot {
            project_id: pid,
            issues: vec![
                issue(10, None, &["aprovada"]),
                issue(11, Some(10), &[]),
                issue(12, Some(10), &["aprovada"]),
            ],
            ..Default::default()
        })
        .unwrap();
        let epic = l
            .ensure_work_item(pid, 10, ct_core::WorkItemKind::Epic)
            .unwrap();
        let err = l.start_sub_issue(epic.id, 11, None, None).unwrap_err();
        assert!(err.to_string().contains("aguardando aprovação"), "{err}");
        assert!(l.find_work_item(pid, 11).unwrap().is_none());
        assert!(l.start_sub_issue(epic.id, 12, None, None).unwrap().1);

        // Desligado no hub: a mesma sub-issue começa.
        let p2 = ConfigProject {
            approval: ApprovalConfig::default(),
            rev: 2,
            ..p.clone()
        };
        let r = l
            .apply_hub_config(&resp(2, vec![p2.clone()]), path)
            .unwrap();
        assert_eq!(r.updated, vec!["deep-ion-ai/acme-web"]);
        assert!(!l.get_project(pid).unwrap().approval.required);
        assert!(serde_json::to_value(&p2).unwrap().get("approval").is_none());
        assert!(l.start_sub_issue(epic.id, 11, None, None).unwrap().1);

        // Hub anterior à #124: sem o campo.
        let v = serde_json::json!({
            "owner": "deep-ion-ai", "repo": "acme-web", "name": "acme-web",
            "base_branch": "develop", "protected_branches": [], "repo_path": "", "rev": 3
        });
        let antigo: ConfigProject = serde_json::from_value(v).unwrap();
        assert_eq!(antigo.approval, ApprovalConfig::default());
    }

    /// Configuração de release (#204): vem no pull, muda com ele, e o
    /// padrão (desligada) não vai no JSON.
    #[test]
    fn pull_com_configuracao_de_release() {
        let l = Ledger::open_in_memory().unwrap();
        let on = ct_core::ReleaseConfig {
            enabled: true,
            ..Default::default()
        };
        let p = ConfigProject {
            release: on.clone(),
            ..cp("acme-web", 1)
        };
        l.apply_hub_config(&resp(1, vec![p.clone()]), path).unwrap();
        let pid = l.list_projects().unwrap()[0].id;
        assert_eq!(l.get_project(pid).unwrap().release, on);

        let p2 = ConfigProject {
            release: Default::default(),
            rev: 2,
            ..p
        };
        let r = l
            .apply_hub_config(&resp(2, vec![p2.clone()]), path)
            .unwrap();
        assert_eq!(r.updated.len(), 1);
        assert!(!l.get_project(pid).unwrap().release.enabled);
        assert!(serde_json::to_value(&p2).unwrap().get("release").is_none());
    }
}

#[cfg(test)]
mod conexoes_tests {
    use super::*;
    use serde_json::json;

    /// #277: o pull não preenche nada no cadastro; o projeto gravado fica
    /// só com a referência, e as conexões vão para o cache, de onde o
    /// runtime as lê. Secret, arquivo e comando não geram aviso.
    #[test]
    fn cadastro_fica_so_com_a_conexao_e_o_cache_guarda_as_conexoes() {
        let cfg: ConfigResponse = serde_json::from_value(json!({
            "config_rev": 7,
            "changed": true,
            "projects": [{
                "owner": "acme", "repo": "acme-web", "name": "Acme Web",
                "base_branch": "main", "protected_branches": ["main"],
                "repo_path": "", "rev": 7,
                "tracker": { "kind": "jira", "project_key": "ACME",
                             "jql": "labels = acme-web", "connection": 1 },
                "forge": { "kind": "gitlab", "path": "acme/web", "connection": 2 }
            }],
            "connections": [
                { "id": 1, "name": "jira-acme", "kind": "jira",
                  "endpoint": "https://jira.example.com",
                  "credential": { "kind": "secret", "name": "JIRA_TOKEN_ACME" },
                  "options": { "config_file": "jira-acme.yml" },
                  "created_at": 0, "updated_at": 0 },
                { "id": 2, "name": "gitlab-acme", "kind": "gitlab",
                  "endpoint": "gitlab.example.com",
                  "credential": { "kind": "file", "path": "~/.acme/gitlab" },
                  "options": {}, "created_at": 0, "updated_at": 0 }
            ],
            "connection_names": ["gitlab-acme", "jira-acme"]
        }))
        .unwrap();
        assert!(connection_warnings(&cfg, &Default::default()).is_empty());
        let l = Ledger::open_in_memory().unwrap();
        l.apply_hub_config(&cfg, |p| format!("/r/{}", p.repo))
            .unwrap();
        let p = l.project_by_key("acme/acme-web").unwrap().unwrap();
        assert_eq!(p.tracker.jira().unwrap().connection, Some(1));
        assert_eq!(p.forge.gitlab().unwrap().connection, Some(2));
        for json in [p.tracker.config_json(), p.forge.config_json()] {
            let v: serde_json::Value = serde_json::from_str(&json).unwrap();
            for k in ["url", "host", "credential_cmd", "config_file"] {
                assert!(v.get(k).is_none(), "{json}");
            }
        }
        let (conns, names) = l.hub_connections().unwrap();
        assert_eq!(conns.len(), 2);
        assert_eq!(names, ["gitlab-acme", "jira-acme"]);
        // A leitura sai das conexões em cache.
        let (r, gaps) = ct_core::provider::resolve_connections(&p.tracker, &p.forge, &conns, |c| {
            c.credential.clone()
        });
        assert!(gaps.is_empty(), "{gaps:?}");
        assert_eq!(r.jira_config_file(), "jira-acme.yml");
        assert_eq!(
            r.jira_prefix(),
            r#"JIRA_CONFIG_FILE=jira-acme.yml JIRA_API_TOKEN="$(ctower secret get JIRA_TOKEN_ACME)" jira"#
        );
        assert!(l
            .connection_warnings(&Default::default())
            .unwrap()
            .is_empty());
    }

    /// Projeto sem conexão, conexão ausente e fonte sem comando viram aviso.
    #[test]
    fn conexao_faltando_gera_aviso() {
        let cfg: ConfigResponse = serde_json::from_value(json!({
            "config_rev": 7,
            "changed": true,
            "projects": [{
                "owner": "acme", "repo": "acme-web", "name": "Acme Web",
                "base_branch": "main", "protected_branches": ["main"],
                "repo_path": "", "rev": 7,
                "tracker": { "kind": "jira", "project_key": "ACME", "connection": 9 },
                "forge": { "kind": "gitlab", "path": "acme/web" }
            }, {
                "owner": "acme", "repo": "acme-api", "name": "Acme API",
                "base_branch": "main", "protected_branches": ["main"],
                "repo_path": "", "rev": 7,
                "tracker": { "kind": "jira", "project_key": "API", "connection": 1 },
                "forge": { "kind": "gitlab", "path": "acme/api", "connection": 1 }
            }],
            "connections": [
                { "id": 1, "name": "jira-acme", "kind": "jira",
                  "endpoint": "https://jira.example.com",
                  "credential": { "kind": "none" },
                  "options": {}, "created_at": 0, "updated_at": 0 }
            ]
        }))
        .unwrap();
        let avisos = connection_warnings(&cfg, &Default::default());
        assert_eq!(avisos.len(), 4, "{avisos:?}");
        assert!(
            avisos[0].contains("conexão 9 do Jira ausente"),
            "{avisos:?}"
        );
        assert!(
            avisos[1].contains("não tem conexão do GitLab"),
            "{avisos:?}"
        );
        assert!(
            avisos[2].contains("jira-acme não tem comando de credencial"),
            "{avisos:?}"
        );
        // A conexão 1 é do Jira: não serve de GitLab.
        assert!(
            avisos[3].contains("conexão 1 do GitLab ausente"),
            "{avisos:?}"
        );
        // A sobrescrita do ambiente dá o comando que faltava.
        let avisos = connection_warnings(&cfg, &sobrescrita("jira-acme", "pass show a/jira"));
        assert_eq!(avisos.len(), 3, "{avisos:?}");
    }

    fn cfg_com_jira(changed: bool) -> ConfigResponse {
        serde_json::from_value(json!({
            "config_rev": 7,
            "changed": changed,
            "projects": if changed { json!([{
                "owner": "acme", "repo": "acme-web", "name": "Acme Web",
                "base_branch": "main", "protected_branches": ["main"],
                "repo_path": "", "rev": 7,
                "tracker": { "kind": "jira", "project_key": "ACME",
                             "jql": "labels = acme-web", "connection": 1 }
            }]) } else { json!(null) },
            "connections": [
                { "id": 1, "name": "jira-acme", "kind": "jira",
                  "endpoint": "https://jira.example.com",
                  "credential": { "kind": "command", "cmd": "pass show a/jira | head -1" },
                  "options": {}, "created_at": 0, "updated_at": 0 }
            ],
            // Todas as conexões do hub: `jira-livre` existe, sem projeto
            // atribuído a este ambiente.
            "connection_names": ["jira-acme", "jira-livre"]
        }))
        .unwrap()
    }

    fn sobrescrita(name: &str, cmd: &str) -> ct_core::ConnectionOverrides {
        let mut ov = ct_core::ConnectionOverrides::default();
        ov.0.insert(
            name.into(),
            ct_core::ConnectionOverride {
                credential_cmd: cmd.into(),
            },
        );
        ov
    }

    /// Pull sem mudança no hub (`changed: false`): o ledger segue com as
    /// conexões do último pull com mudança, e os avisos saem delas.
    #[test]
    fn pull_sem_mudanca_mantem_as_conexoes() {
        let l = Ledger::open_in_memory().unwrap();
        assert!(!l.hub_connections_cached().unwrap());
        l.apply_hub_config(&cfg_com_jira(true), |p| format!("/r/{}", p.repo))
            .unwrap();
        assert!(l.hub_connections_cached().unwrap());
        l.apply_hub_config(&cfg_com_jira(false), |p| format!("/r/{}", p.repo))
            .unwrap();
        assert_eq!(l.hub_connections().unwrap().0.len(), 1);
        let avisos = l
            .connection_warnings(&sobrescrita("jira-acme", "/usr/bin/b"))
            .unwrap();
        assert!(avisos.is_empty(), "{avisos:?}");
    }

    /// Sobrescrita que não casa com conexão (renomeada ou apagada no hub)
    /// gera aviso; o ambiente cai na fonte da conexão do hub.
    #[test]
    fn sobrescrita_orfa_gera_aviso() {
        let cfg = cfg_com_jira(true);
        let ov = sobrescrita("jira-antigo", "/usr/bin/a");
        let avisos = connection_warnings(&cfg, &ov);
        assert!(
            avisos.iter().any(|a| a.contains("jira-antigo")),
            "{avisos:?}"
        );
    }

    /// Sobrescrita de conexão que existe no hub, mas sem projeto atribuído
    /// a este ambiente, não é órfã (#270): nem no pull com mudança nem na
    /// reaplicação do cache.
    #[test]
    fn sobrescrita_de_conexao_sem_projeto_nao_e_orfa() {
        let cfg = cfg_com_jira(true);
        let ov = sobrescrita("jira-livre", "/usr/bin/a");
        let avisos = connection_warnings(&cfg, &ov);
        assert!(avisos.is_empty(), "{avisos:?}");

        let l = Ledger::open_in_memory().unwrap();
        l.apply_hub_config(&cfg_com_jira(true), |p| format!("/r/{}", p.repo))
            .unwrap();
        l.apply_hub_config(&cfg_com_jira(false), |p| format!("/r/{}", p.repo))
            .unwrap();
        let avisos = l.connection_warnings(&ov).unwrap();
        assert!(avisos.is_empty(), "{avisos:?}");
        // Nome que o hub não conhece segue avisando, pelo cache também.
        let avisos = l
            .connection_warnings(&sobrescrita("jira-antigo", "/usr/bin/a"))
            .unwrap();
        assert!(
            avisos.iter().any(|a| a.contains("jira-antigo")),
            "{avisos:?}"
        );
    }

    /// Cache gravado antes da #270 (sem os nomes) não conta como completo:
    /// o próximo pull pede o conjunto inteiro, que traz os nomes.
    #[test]
    fn cache_sem_nomes_pede_conjunto_completo() {
        let l = Ledger::open_in_memory().unwrap();
        l.apply_hub_config(&cfg_com_jira(true), |p| format!("/r/{}", p.repo))
            .unwrap();
        assert!(l.hub_connections_cached().unwrap());
        l.conn
            .execute("UPDATE hub_connection_cache SET names = NULL", [])
            .unwrap();
        assert!(!l.hub_connections_cached().unwrap());
    }
}
