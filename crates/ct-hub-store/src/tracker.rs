//! Projetos Jira + GitLab no hub (spec do Jira e GitLab §5, issue #348):
//! ambiente de sync e o espelho que só ele envia.
//!
//! O hub não sincroniza projeto Jira (não alcança o Jira nem o GitLab). Um
//! dos ambientes atribuídos, o **ambiente de sync** (`project.sync_env_id`),
//! manda pelo outbox as fotografias `issue_mirror`, `pr_mirror` e
//! `tracker_status`, que o hub aplica no `issue_cache`, `pr_cache` e
//! `sync_state`, as mesmas tabelas do sync do GitHub. O `pr_mirror` traz
//! também os checks do head e o review do MR (#134), aplicados no
//! `pr_checks` e no `pr_review_item`. Linhas de espelho de
//! qualquer outro ambiente são descartadas com ack: um escritor só por
//! projeto.
//!
//! A primeira atribuição de um projeto Jira sem ambiente de sync vira o
//! ambiente de sync, na mesma transação (`add_assignment`). Remover a
//! atribuição dele deixa o projeto sem ambiente de sync; o hub nunca escolhe
//! outro sozinho.

use super::{Hub, HubProject};
use crate::sync::project_key;
use crate::{LedgerError, PrRow, Result, SyncChange};
use ct_core::{now_ms, TrackerKind, TrackerReadiness};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

/// Último `tracker_status` aceito do ambiente de sync (`hub.projects.list`).
/// O sync em si (tentativa, sucesso, erro) está no `sync` da visão.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HubTrackerStatus {
    /// Ambiente que relatou (o de sync quando o relato chegou).
    pub env_id: String,
    pub env_name: String,
    /// Quando o hub recebeu (ms).
    pub received_at: i64,
    pub readiness: TrackerReadiness,
}

impl Hub {
    /// Aplica uma linha do espelho do rastreador (`issue_mirror`,
    /// `pr_mirror`, `tracker_status`) se `env` é o ambiente de sync do
    /// projeto Jira ou GitLab. `false` = descartada (outro ambiente, projeto
    /// GitHub ou sem ambiente de sync).
    pub(super) fn apply_mirror(&self, env: &str, change: &SyncChange) -> Result<bool> {
        let (owner, repo) = match change {
            SyncChange::IssueMirror(m) => (&m.owner, &m.repo),
            SyncChange::PrMirror(m) => (&m.owner, &m.repo),
            SyncChange::TrackerStatus(t) => (&t.owner, &t.repo),
            _ => unreachable!("só linhas de espelho"),
        };
        let row: Option<(i64, String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT id, tracker_kind, sync_env_id FROM project
                 WHERE key = ?1 AND deleted_at IS NULL",
                [project_key(owner, repo)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((pid, kind, sync_env)) = row else {
            return Ok(false);
        };
        let by_env = kind
            .parse::<TrackerKind>()
            .is_ok_and(TrackerKind::synced_by_env);
        if !by_env || sync_env.as_deref() != Some(env) {
            return Ok(false);
        }
        let now = now_ms();
        match change {
            SyncChange::IssueMirror(m) if m.removed => {
                // Saiu do JQL do projeto. Com work item no hub (de qualquer
                // ambiente), a issue fica, para a árvore não perdê-la.
                if self
                    .find_work_item(owner, repo, m.issue.gh_number)?
                    .is_none()
                {
                    self.conn.execute(
                        "DELETE FROM issue_cache WHERE project_id = ?1 AND gh_number = ?2",
                        params![pid, m.issue.gh_number],
                    )?;
                }
            }
            SyncChange::IssueMirror(m) => {
                self.gh().upsert_issue(pid, &m.issue, now)?;
            }
            SyncChange::PrMirror(m) => {
                // O work item costuma vir antes no outbox; se não veio, nasce
                // aqui, como numa sessão ou evento.
                let wi = self.ensure_work_item(owner, repo, m.gh_number)?;
                let pr = PrRow {
                    number: m.pr.number,
                    work_item_id: wi,
                    head: m.pr.head.clone(),
                    base: m.pr.base.clone(),
                    state: m.pr.state,
                    url: m.pr.url.clone(),
                    updated_at: m.pr.updated_at,
                    head_sha: m.pr.head_sha.clone(),
                };
                self.gh().upsert_pr(pid, &pr, now)?;
                // Checks e review do MR (#134): a fotografia do ambiente
                // substitui a do hub. Sem `feedback` (ambiente anterior),
                // fica o que havia.
                if let Some(f) = &m.feedback {
                    match (&f.checks, pr.state) {
                        (Some(c), ct_core::PrState::Open) if c.pr_number == pr.number => {
                            self.gh().put_pr_checks(pid, c)?;
                        }
                        _ => {
                            self.gh().delete_pr_checks(pid, pr.number)?;
                        }
                    }
                    if let Some(read_at) = f.reviews_read_at {
                        self.gh().apply_pr_reviews(
                            pid,
                            &[crate::PrReviews {
                                number: pr.number,
                                pr_updated_at: read_at,
                                threads: f.threads.clone(),
                                changes_requested: f.changes_requested.clone(),
                            }],
                        )?;
                    }
                }
            }
            SyncChange::TrackerStatus(t) => {
                // A fotografia do ambiente substitui a anterior; um ciclo sem
                // sucesso ainda não visto (`last_ok_at` nulo) não apaga o
                // último sucesso conhecido. O `jira me` da prontidão é o
                // "eu" do projeto (#149); sem ele (falhou, ambiente
                // anterior), fica o último conhecido.
                let me = t
                    .readiness
                    .jira
                    .me
                    .as_deref()
                    .filter(|m| !m.trim().is_empty());
                self.conn.execute(
                    "INSERT INTO sync_state (project_id, last_attempt_at, last_ok_at, last_error,
                        failures, failing_since, me)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (project_id) DO UPDATE SET
                        last_attempt_at = excluded.last_attempt_at,
                        last_ok_at = coalesce(excluded.last_ok_at, sync_state.last_ok_at),
                        last_error = excluded.last_error,
                        failures = excluded.failures,
                        failing_since = excluded.failing_since,
                        me = coalesce(excluded.me, sync_state.me)",
                    params![
                        pid,
                        t.last_attempt_at,
                        t.last_ok_at,
                        t.last_error,
                        t.failures,
                        t.failing_since,
                        me
                    ],
                )?;
                let readiness =
                    serde_json::to_string(&t.readiness).expect("TrackerReadiness serializa");
                self.conn.execute(
                    "INSERT INTO tracker_status (project_id, env_id, received_at, readiness)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (project_id) DO UPDATE SET env_id = excluded.env_id,
                        received_at = excluded.received_at, readiness = excluded.readiness",
                    params![pid, env, now, readiness],
                )?;
            }
            _ => unreachable!(),
        }
        Ok(true)
    }

    /// Último `tracker_status` aceito do projeto.
    pub fn tracker_status(&self, project_id: i64) -> Result<Option<HubTrackerStatus>> {
        let row: Option<(String, Option<String>, i64, String)> = self
            .conn
            .query_row(
                "SELECT t.env_id, e.name, t.received_at, t.readiness FROM tracker_status t
                 LEFT JOIN env e ON e.env_id = t.env_id WHERE t.project_id = ?1",
                [project_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((env_id, name, received_at, readiness)) = row else {
            return Ok(None);
        };
        let readiness = serde_json::from_str(&readiness).map_err(|e| {
            LedgerError::Corrupt(format!("prontidão ilegível do projeto {project_id}: {e}"))
        })?;
        Ok(Some(HubTrackerStatus {
            env_name: name.unwrap_or_else(|| env_id.clone()),
            env_id,
            received_at,
            readiness,
        }))
    }

    /// `sync_env_id` = `env_id` no projeto, na transação de quem chama:
    /// confere que o rastreador é lido pelo ambiente (Jira ou GitLab) e que o
    /// ambiente está atribuído a ele.
    /// Devolve `false` se já era o ambiente de sync (nada muda).
    pub(super) fn set_sync_env_in_tx(
        &self,
        p: &HubProject,
        env_id: &str,
        env_label: &str,
        rev: i64,
    ) -> Result<bool> {
        if !p.tracker.kind().synced_by_env() {
            return Err(LedgerError::Conflict(format!(
                "{}/{} é um projeto GitHub: o hub sincroniza, sem ambiente de sync",
                p.gh_owner, p.gh_repo
            )));
        }
        if p.sync_env_id.as_deref() == Some(env_id) {
            return Ok(false);
        }
        let assigned: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM assignment
                            WHERE project_id = ?1 AND env_id = ?2 AND removed_at IS NULL)",
            params![p.id, env_id],
            |r| r.get(0),
        )?;
        if !assigned {
            return Err(LedgerError::Conflict(format!(
                "o ambiente de sync precisa estar atribuído a {}/{}: atribua o projeto a \
                 {env_label} antes",
                p.gh_owner, p.gh_repo
            )));
        }
        self.ensure_env_row(env_id)?;
        self.conn.execute(
            "UPDATE project SET sync_env_id = ?2, rev = ?3 WHERE id = ?1",
            params![p.id, env_id, rev],
        )?;
        Ok(true)
    }

    /// Linha em `env` para a chave estrangeira de `sync_env_id`: o ambiente
    /// pode estar atribuído só pelo token preso a ele, sem ter enviado nada
    /// ainda. O nome vem do token.
    pub(super) fn ensure_env_row(&self, env_id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO env (env_id, name, created_at)
             VALUES (?1, coalesce((SELECT name FROM env_token WHERE env_id = ?1), ?1), ?2)
             ON CONFLICT (env_id) DO NOTHING",
            params![env_id, now_ms()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        HealthFilter, HealthKind, HealthThresholds, HubProjectPatch, IssueMirrorChange, IssueRow,
        MirrorPr, NewHubProject, OutboxEntry, PrMirrorChange, ProjectProvider, Severity,
        TrackerStatusChange,
    };
    use ct_core::{
        ForgeConfig, GitlabConfig, JiraConfig, JiraFieldInfo, JiraReadiness, PrState,
        TrackerConfig, TrackerReadiness,
    };

    const OWNER: &str = "grupo/projeto";
    const REPO: &str = "app";
    const MIN: i64 = 60_000;

    fn jira() -> ProjectProvider {
        ProjectProvider {
            docs: Default::default(),
            session_templates: Default::default(),
            approval: Default::default(),
            tracker: TrackerConfig::Jira(JiraConfig {
                project_key: "PROJ".into(),
                type_map: ct_core::default_type_map(),
                active_sprint_only: true,
                connection: Some(JIRA_CONN),
                ..Default::default()
            }),
            forge: ForgeConfig::Gitlab(GitlabConfig {
                connection: Some(GITLAB_CONN),
                path: "grupo/projeto/app".into(),
                clone_url: "https://gitlab.example.com/grupo/projeto/app.git".into(),
            }),
            branch_pattern: Some("{key}".into()),
            attribution: false,
        }
    }

    /// Conexões do Jira e do GitLab que o projeto do exemplo referencia.
    const JIRA_CONN: i64 = 1;
    const GITLAB_CONN: i64 = 2;

    /// Hub vazio com as duas conexões do exemplo (#277).
    fn hub_com_conexoes() -> Hub {
        use crate::connection::NewConnection;
        use ct_core::provider::{CredentialSource, ProviderKind};
        let hub = Hub::open_in_memory().unwrap();
        for (id, name, kind, endpoint) in [
            (
                JIRA_CONN,
                "jira-acme",
                ProviderKind::Jira,
                "https://jira.example.com",
            ),
            (
                GITLAB_CONN,
                "gitlab-acme",
                ProviderKind::Gitlab,
                "gitlab.example.com",
            ),
        ] {
            let c = hub
                .add_connection(&NewConnection {
                    name: name.into(),
                    kind,
                    endpoint: endpoint.into(),
                    credential: CredentialSource::Command {
                        cmd: format!("pass show {kind} | head -1"),
                    },
                    options: serde_json::json!({}),
                })
                .unwrap();
            assert_eq!(c.id, id);
        }
        hub
    }

    fn novo() -> NewHubProject {
        NewHubProject {
            owner: OWNER.into(),
            repo: REPO.into(),
            name: REPO.into(),
            base_branch: "develop".into(),
            protected_branches: vec!["develop".into()],
        }
    }

    /// Hub com o projeto Jira cadastrado e os ambientes `a` e `b` conhecidos
    /// (já falaram com o hub).
    fn hub_jira() -> Hub {
        let hub = hub_com_conexoes();
        hub.add_project_with(&novo(), &jira()).unwrap();
        for e in ["a", "b"] {
            hub.ingest(e, e, &[]).unwrap();
        }
        hub
    }

    fn entry(seq: i64, change: SyncChange) -> OutboxEntry {
        OutboxEntry {
            seq,
            created_at: 1,
            change,
        }
    }

    fn issue(n: i64, state: &str) -> SyncChange {
        SyncChange::IssueMirror(IssueMirrorChange {
            owner: OWNER.into(),
            repo: REPO.into(),
            issue: IssueRow {
                gh_number: n,
                title: format!("Issue {n}"),
                state: state.into(),
                labels: vec![],
                parent_number: Some(5014),
                has_sub_issues: false,
                url: format!("https://jira.example.com/browse/PROJ-{n}"),
                updated_at: 10,
                ..Default::default()
            },
            removed: false,
        })
    }

    fn mr(n: i64, iid: i64) -> SyncChange {
        SyncChange::PrMirror(PrMirrorChange {
            owner: OWNER.into(),
            repo: REPO.into(),
            gh_number: n,
            pr: MirrorPr {
                number: iid,
                head: format!("PROJ-{n}"),
                base: "develop".into(),
                state: PrState::Open,
                url: format!("https://gitlab.example.com/grupo/projeto/app/-/merge_requests/{iid}"),
                updated_at: 20,
                head_sha: Some("abc".into()),
            },
            feedback: None,
        })
    }

    fn status(ok: Option<i64>, error: Option<&str>) -> SyncChange {
        SyncChange::TrackerStatus(TrackerStatusChange {
            owner: OWNER.into(),
            repo: REPO.into(),
            last_attempt_at: 30,
            last_ok_at: ok,
            last_error: error.map(String::from),
            failures: i64::from(error.is_some()),
            failing_since: error.map(|_| 30),
            readiness: TrackerReadiness {
                owner: OWNER.into(),
                repo: REPO.into(),
                checked_at: 30,
                jira: JiraReadiness {
                    cli: Some("1.7.0".into()),
                    config_present: true,
                    credential_ok: error.is_none(),
                    me: error.is_none().then(|| "fulano".into()),
                    custom_fields: vec![JiraFieldInfo {
                        id: "customfield_10099".into(),
                        name: "Responsável pela implementação".into(),
                        datatype: "user".into(),
                    }],
                    ..Default::default()
                },
                ..Default::default()
            },
        })
    }

    fn project(hub: &Hub) -> HubProject {
        hub.find_project(OWNER, REPO).unwrap().unwrap()
    }

    #[test]
    fn cadastro_jira_gitlab_guarda_rastreador_forja_e_padrao() {
        let hub = hub_com_conexoes();
        let added = hub.add_project_with(&novo(), &jira()).unwrap();
        let p = added.project;
        assert_eq!(p.tracker, jira().tracker);
        assert_eq!(p.forge, jira().forge);
        assert_eq!(p.branch_pattern.as_deref(), Some("{key}"));
        assert!(!p.attribution);
        assert_eq!(p.sync_env_id, None);
        assert_eq!(p.item_ref(5450), "PROJ-5450");
        // Endereço e credencial ficam na conexão, não no cadastro (#277).
        let cfg: String = hub
            .conn
            .query_row(
                "SELECT tracker_config FROM project WHERE id = ?1",
                [p.id],
                |r| r.get(0),
            )
            .unwrap();
        let cfg: serde_json::Value = serde_json::from_str(&cfg).unwrap();
        assert_eq!(cfg["connection"], JIRA_CONN);
        for k in ["url", "credential_cmd", "config_file"] {
            assert!(cfg.get(k).is_none(), "{cfg}");
        }
    }

    /// Projeto GitLab + GitLab (épico #460): o rastreador usa a conexão e o
    /// caminho da forja, e volta igual do banco.
    fn gitlab_gitlab() -> ProjectProvider {
        ProjectProvider {
            tracker: TrackerConfig::Gitlab(ct_core::GitlabTrackerConfig {
                path: "grupo/projeto/app".into(),
                labels: vec!["time-a".into()],
                milestone: "v1.0".into(),
                max_issues: 200,
                label_map: ct_core::default_label_map(),
                connection: Some(GITLAB_CONN),
                ..Default::default()
            }),
            branch_pattern: None,
            ..jira()
        }
    }

    #[test]
    fn cadastro_gitlab_gitlab_guarda_e_le_de_volta() {
        let hub = hub_com_conexoes();
        let pv = gitlab_gitlab();
        let p = hub.add_project_with(&novo(), &pv).unwrap().project;
        assert_eq!(p.tracker, pv.tracker);
        assert_eq!(p.forge, pv.forge);
        assert_eq!(p.sync_env_id, None);
        assert_eq!(p.item_ref(12), "grupo/projeto/app#12");
        let lido = project(&hub);
        assert_eq!(
            (lido.tracker, lido.forge),
            (pv.tracker.clone(), pv.forge.clone())
        );
        let (kind, cfg): (String, String) = hub
            .conn
            .query_row(
                "SELECT tracker_kind, tracker_config FROM project WHERE id = ?1",
                [p.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(kind, "gitlab");
        let cfg: serde_json::Value = serde_json::from_str(&cfg).unwrap();
        assert_eq!(cfg["connection"], GITLAB_CONN);
        assert_eq!(cfg["labels"], serde_json::json!(["time-a"]));
        assert!(
            cfg.get("kind").is_none() && cfg.get("host").is_none(),
            "{cfg}"
        );
        // A conexão do rastreador tem de ser do GitLab e a mesma da forja.
        let mut jira_no_gitlab = gitlab_gitlab();
        *jira_no_gitlab.tracker.connection_mut() = Some(JIRA_CONN);
        let err = jira_no_gitlab.validate().unwrap_err();
        assert!(err.contains("usam a mesma conexão"), "{err}");
        let err = hub
            .check_project_connections(&ProjectProvider {
                forge: ForgeConfig::Gitlab(GitlabConfig {
                    connection: Some(JIRA_CONN),
                    ..Default::default()
                }),
                ..jira_no_gitlab
            })
            .unwrap_err()
            .to_string();
        assert!(err.contains("é do tipo jira"), "{err}");
    }

    #[test]
    fn cadastro_recusa_combinacao_e_padrao_invalidos() {
        let hub = hub_com_conexoes();
        let github_gitlab = ProjectProvider {
            tracker: TrackerConfig::Github(Default::default()),
            ..jira()
        };
        let jira_github = ProjectProvider {
            forge: ForgeConfig::Github(Default::default()),
            ..jira()
        };
        let gitlab_github = ProjectProvider {
            forge: ForgeConfig::Github(Default::default()),
            ..gitlab_gitlab()
        };
        for pv in [github_gitlab, jira_github, gitlab_github] {
            let err = hub.add_project_with(&novo(), &pv).unwrap_err().to_string();
            assert!(
                err.contains("combinação de rastreador e forja não suportada"),
                "{err}"
            );
        }
        for pat in ["{prefix}/{slug}", "{x}-{n}", "a..{n}"] {
            let pv = ProjectProvider {
                branch_pattern: Some(pat.into()),
                ..jira()
            };
            assert!(hub.add_project_with(&novo(), &pv).is_err(), "{pat}");
        }
        // Sem conexão do Jira ou do GitLab: recusado (#277).
        let mut sem_jira = jira();
        if let TrackerConfig::Jira(j) = &mut sem_jira.tracker {
            j.connection = None;
        }
        let err = hub
            .add_project_with(&novo(), &sem_jira)
            .unwrap_err()
            .to_string();
        assert!(err.contains("escolha a conexão do Jira"), "{err}");
        let mut sem_gitlab = jira();
        if let ForgeConfig::Gitlab(g) = &mut sem_gitlab.forge {
            g.connection = None;
        }
        let err = hub
            .add_project_with(&novo(), &sem_gitlab)
            .unwrap_err()
            .to_string();
        assert!(err.contains("escolha a conexão do GitLab"), "{err}");
        // Fora do modo sprint ativa: JQL obrigatório e limite de 1 a 5000.
        let filtro = |jql: &str, max: u32| {
            let mut pv = jira();
            if let TrackerConfig::Jira(j) = &mut pv.tracker {
                j.active_sprint_only = false;
                j.jql = jql.into();
                j.max_issues = max;
            }
            pv
        };
        let err = filtro("  ", 100).validate().unwrap_err();
        assert!(err.contains("informe o JQL do sync"), "{err}");
        for max in [0, 5001] {
            let err = hub
                .add_project_with(&novo(), &filtro("labels = web", max))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("limite de issues sincronizadas inválido"),
                "{err}"
            );
        }
        assert!(filtro("labels = web", 1).validate().is_ok());
        assert!(filtro("labels = web", 5000).validate().is_ok());
        // Cadastro anterior (sem JQL nem modo): a edição que não manda o
        // rastreador não confere o filtro.
        assert!(filtro("", 100).validate_base().is_ok());
        // Campos do projeto: ID e rótulo preenchidos, sem ID repetido, até 20.
        let extras = |fields: &[(&str, &str)]| {
            let mut pv = jira();
            if let TrackerConfig::Jira(j) = &mut pv.tracker {
                j.extra_fields = fields
                    .iter()
                    .map(|(id, label)| ct_core::JiraExtraField {
                        id: (*id).into(),
                        label: (*label).into(),
                    })
                    .collect();
            }
            pv
        };
        let err = hub
            .add_project_with(&novo(), &extras(&[("customfield_1", "A"), (" ", "B")]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("informe o campo do Jira na linha 2"), "{err}");
        let err = extras(&[("customfield_1", "  ")]).validate().unwrap_err();
        assert!(
            err.contains("informe o rótulo na tela do campo customfield_1"),
            "{err}"
        );
        let err = extras(&[("customfield_1", "A"), (" customfield_1 ", "B")])
            .validate()
            .unwrap_err();
        assert!(
            err.contains("o campo customfield_1 aparece mais de uma vez (linha 2)"),
            "{err}"
        );
        let ids: Vec<String> = (0..21).map(|i| format!("customfield_{i}")).collect();
        let muitos: Vec<(&str, &str)> = ids.iter().map(|id| (id.as_str(), "X")).collect();
        let err = extras(&muitos).validate().unwrap_err();
        assert!(err.contains("no máximo 20 campos"), "{err}");
        assert!(extras(&muitos[..20]).validate().is_ok());
        // ID digitado à mão, fora do catálogo, é aceito.
        assert!(extras(&[("customfield_99999", "Manual")])
            .validate()
            .is_ok());
        // Nada foi gravado.
        assert!(hub.find_project(OWNER, REPO).unwrap().is_none());
    }

    #[test]
    fn primeira_atribuicao_vira_o_ambiente_de_sync() {
        let hub = hub_jira();
        let a = hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        assert!(a.sync_env);
        let b = hub.add_assignment(OWNER, REPO, "b", None).unwrap();
        assert!(!b.sync_env);
        assert_eq!(project(&hub).sync_env_id.as_deref(), Some("a"));
        let ep = Some(hub.config_epoch().unwrap());
        assert!(hub.env_config("a", None, ep).unwrap().projects.unwrap()[0].sync);
        assert!(!hub.env_config("b", None, ep).unwrap().projects.unwrap()[0].sync);

        // Projeto GitHub nunca ganha ambiente de sync.
        hub.add_project(&NewHubProject {
            owner: "deep-ion-ai".into(),
            repo: "demo".into(),
            ..novo()
        })
        .unwrap();
        assert!(
            !hub.add_assignment("deep-ion-ai", "demo", "a", None)
                .unwrap()
                .sync_env
        );
        let gh = hub.find_project("deep-ion-ai", "demo").unwrap().unwrap();
        assert_eq!(gh.sync_env_id, None);
        let err = hub
            .update_project(
                "deep-ion-ai",
                "demo",
                &HubProjectPatch {
                    sync_env: Some("a".into()),
                    ..Default::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("projeto GitHub"), "{err}");
    }

    #[test]
    fn ambiente_de_sync_so_entre_os_atribuidos_e_troca_incrementa_config_rev() {
        let hub = hub_jira();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let sync_b = HubProjectPatch {
            sync_env: Some("b".into()),
            ..Default::default()
        };
        let err = hub
            .update_project(OWNER, REPO, &sync_b)
            .unwrap_err()
            .to_string();
        assert!(err.contains("precisa estar atribuído"), "{err}");
        assert_eq!(project(&hub).sync_env_id.as_deref(), Some("a"));

        hub.add_assignment(OWNER, REPO, "b", None).unwrap();
        let rev = hub.config_rev().unwrap();
        let p = hub.update_project(OWNER, REPO, &sync_b).unwrap();
        assert_eq!(p.sync_env_id.as_deref(), Some("b"));
        assert_eq!(hub.config_rev().unwrap(), rev + 1);
        // Os dois ambientes recebem a mudança no pull seguinte.
        let ep = Some(hub.config_epoch().unwrap());
        for (env, sync) in [("a", false), ("b", true)] {
            let c = hub.env_config(env, Some(rev), ep).unwrap();
            assert!(c.changed);
            let cp = &c.projects.unwrap()[0];
            assert_eq!(cp.sync, sync, "{env}");
            assert!(cp.rev > rev, "{env}");
        }

        // Remover a atribuição do ambiente de sync deixa o projeto sem; o hub
        // não escolhe o outro sozinho.
        hub.remove_assignment(OWNER, REPO, "b").unwrap();
        assert_eq!(project(&hub).sync_env_id, None);
        // Reatribuir um ambiente ao projeto sem ambiente de sync o elege.
        assert!(hub.add_assignment(OWNER, REPO, "b", None).unwrap().sync_env);
        assert_eq!(project(&hub).sync_env_id.as_deref(), Some("b"));
        // Remover outro ambiente não mexe no de sync.
        hub.remove_assignment(OWNER, REPO, "a").unwrap();
        assert_eq!(project(&hub).sync_env_id.as_deref(), Some("b"));
    }

    #[test]
    fn edicao_nao_muda_tipo_nem_repositorio() {
        let hub = hub_jira();
        let err = hub
            .update_project(
                OWNER,
                REPO,
                &HubProjectPatch {
                    tracker: Some(TrackerConfig::Github(Default::default())),
                    ..Default::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("rastreador não muda"), "{err}");
        let mut outro = jira().forge;
        if let ForgeConfig::Gitlab(g) = &mut outro {
            g.path = "grupo/projeto/outro".into();
        }
        let err = hub
            .update_project(
                OWNER,
                REPO,
                &HubProjectPatch {
                    forge: Some(outro),
                    ..Default::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("repositório do projeto não muda"), "{err}");
        // JQL, padrão (de volta ao do rastreador) e atribuição mudam.
        let mut t = jira().tracker;
        if let TrackerConfig::Jira(j) = &mut t {
            j.active_sprint_only = false;
            j.jql = "labels = web".into();
            j.max_issues = 250;
        }
        let p = hub
            .update_project(
                OWNER,
                REPO,
                &HubProjectPatch {
                    tracker: Some(t.clone()),
                    branch_pattern: Some(String::new()),
                    attribution: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(p.tracker, t);
        assert_eq!((p.branch_pattern, p.attribution), (None, true));
    }

    /// MR com checks e review (#134): a fotografia do ambiente de sync
    /// vira o `pr_checks` e o `pr_review_item` do hub, como no GitHub.
    #[test]
    fn checks_e_review_do_mr_chegam_ao_hub() {
        use crate::{CheckSource, MirrorFeedback, PrCheck, PrChecks, ReviewThread};
        let hub = hub_jira();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let p = project(&hub);
        let with = |state: PrState, f: Option<MirrorFeedback>| {
            let SyncChange::PrMirror(mut m) = mr(5450, 77) else {
                unreachable!()
            };
            m.pr.state = state;
            m.feedback = f;
            SyncChange::PrMirror(m)
        };
        let check = PrCheck {
            name: "test".into(),
            source: CheckSource::CheckRun,
            conclusion: Some("failure".into()),
            url: Some("https://gitlab.example.com/grupo/projeto/app/-/jobs/9".into()),
            job_id: Some(9),
        };
        let feedback = MirrorFeedback {
            checks: Some(PrChecks {
                pr_number: 77,
                head: "PROJ-5450".into(),
                base: "develop".into(),
                head_sha: "abc".into(),
                state: crate::ChecksState::Failure,
                checks: vec![check.clone()],
                synced_at: 25,
                runs_etag: None,
                status_etag: None,
            }),
            reviews_read_at: Some(20),
            threads: vec![ReviewThread {
                id: "d1".into(),
                path: "src/a.rs".into(),
                line: Some(3),
                outdated: false,
                author: "beltrano".into(),
                author_association: "NONE".into(),
                external: true,
                body: "comentário".into(),
                url: "https://gitlab.example.com/grupo/projeto/app/-/merge_requests/77#note_1"
                    .into(),
                replies: 1,
                created_at: 15,
            }],
            changes_requested: vec![],
        };
        let r = hub
            .ingest(
                "a",
                "a",
                &[entry(1, with(PrState::Open, Some(feedback.clone())))],
            )
            .unwrap();
        assert_eq!(r.applied, 1);
        let wi = hub.find_work_item(OWNER, REPO, 5450).unwrap().unwrap();
        let checks = hub.pr_checks_for_work_item(wi.id).unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].checks, vec![check]);
        assert_eq!(checks[0].state, crate::ChecksState::Failure);
        let fb = hub.pr_feedback_for_work_item(wi.id).unwrap();
        assert_eq!(fb[0].read_at_updated, Some(20));
        assert_eq!(fb[0].threads.len(), 1);
        assert!(fb[0].threads[0].external);
        // A Sala de controle vê o check vermelho do MR.
        let cr = hub.control_room_projects(1).unwrap();
        assert_ne!(
            cr.projects[0].prs[0].checks.state,
            crate::ControlRoomChecksState::None
        );

        // Ambiente anterior (sem `feedback`): o hub mantém o que tinha.
        hub.ingest("a", "a", &[entry(2, with(PrState::Open, None))])
            .unwrap();
        assert_eq!(hub.pr_checks_for_work_item(wi.id).unwrap().len(), 1);

        // Discussão resolvida e MR mesclado: os checks saem, o review
        // fica como a última leitura.
        let done = MirrorFeedback {
            checks: None,
            reviews_read_at: Some(40),
            threads: vec![],
            changes_requested: vec![],
        };
        hub.ingest("a", "a", &[entry(3, with(PrState::Merged, Some(done)))])
            .unwrap();
        assert!(hub.list_pr_checks(p.id).unwrap().is_empty());
        let fb = hub.pr_feedback_for_work_item(wi.id).unwrap();
        assert_eq!(fb[0].read_at_updated, Some(40));
        assert!(fb[0].threads.is_empty());
    }

    #[test]
    fn espelho_so_do_ambiente_de_sync() {
        let hub = hub_jira();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        hub.add_assignment(OWNER, REPO, "b", None).unwrap();
        let p = project(&hub);
        let lote = vec![
            entry(1, issue(5450, "open")),
            entry(2, mr(5450, 77)),
            entry(3, status(Some(30), None)),
        ];

        // De quem não é o ambiente de sync: ack, nada aplicado.
        let r = hub.ingest("b", "b", &lote).unwrap();
        assert_eq!((r.applied, r.mirror_rejected), (0, 3));
        assert_eq!(r.pr_mirrors, 0);
        assert_eq!(r.mirror_rejected_projects, vec!["grupo/projeto/app"]);
        assert_eq!(r.last_seq, 3);
        assert!(hub.list_issues(p.id).unwrap().is_empty());
        assert!(hub.sync_state(p.id).unwrap().is_none());
        assert!(hub.tracker_status(p.id).unwrap().is_none());

        // Do ambiente de sync: issue, MR (com o work item) e o estado.
        let r = hub.ingest("a", "a", &lote).unwrap();
        assert_eq!((r.applied, r.mirror_rejected), (3, 0));
        // O MR aplicado avisa a Sala de controle (#354), que o mostra pela
        // chave do Jira, sem checks no espelho.
        assert_eq!(r.pr_mirrors, 1);
        let cr = hub.control_room_projects(1).unwrap();
        let cp = &cr.projects[0];
        assert_eq!(cp.forge, ct_core::ForgeKind::Gitlab);
        assert_eq!(cp.prs[0].number, 77);
        assert_eq!(cp.prs[0].title.as_deref(), Some("Issue 5450"));
        assert_eq!(cp.prs[0].checks.state, crate::ControlRoomChecksState::None);
        let i = hub.get_issue(p.id, 5450).unwrap().unwrap();
        assert_eq!(
            (i.title.as_str(), i.parent_number),
            ("Issue 5450", Some(5014))
        );
        let wi = hub.find_work_item(OWNER, REPO, 5450).unwrap().unwrap();
        let prs = hub.prs_for_work_item(wi.id).unwrap();
        assert_eq!((prs[0].number, prs[0].head.as_str()), (77, "PROJ-5450"));
        assert_eq!(prs[0].head_sha.as_deref(), Some("abc"));
        let st = hub.sync_state(p.id).unwrap().unwrap();
        assert_eq!((st.last_ok_at, st.last_error), (Some(30), None));
        // O `jira me` da prontidão é o "eu" do projeto (#149).
        assert_eq!(st.me.as_deref(), Some("fulano"));
        assert_eq!(
            hub.tree(OWNER, REPO)
                .unwrap()
                .unwrap()
                .sync
                .unwrap()
                .me
                .as_deref(),
            Some("fulano")
        );
        let ts = hub.tracker_status(p.id).unwrap().unwrap();
        assert_eq!((ts.env_id.as_str(), ts.env_name.as_str()), ("a", "a"));
        assert_eq!(ts.readiness.jira.cli.as_deref(), Some("1.7.0"));
        assert_eq!(ts.readiness.jira.custom_fields[0].id, "customfield_10099");
        let v = hub.project_views().unwrap();
        assert_eq!(v[0].tracker_status.as_ref().unwrap().env_id, "a");

        // Ciclo com erro: guarda o erro e o último sucesso conhecido.
        hub.ingest(
            "a",
            "a",
            &[entry(
                4,
                status(None, Some("o Jira recusou a credencial (401)")),
            )],
        )
        .unwrap();
        let st = hub.sync_state(p.id).unwrap().unwrap();
        assert_eq!(st.last_ok_at, Some(30));
        assert_eq!(
            st.last_error.as_deref(),
            Some("o Jira recusou a credencial (401)")
        );
        // A sequência de falhas vem do ambiente de sync (issue #90).
        assert_eq!((st.failures, st.failing_since), (1, Some(30)));
        // Sem `jira me` no relato, fica o último conhecido.
        assert_eq!(st.me.as_deref(), Some("fulano"));

        // Trocado o ambiente de sync, o antigo deixa de valer.
        hub.update_project(
            OWNER,
            REPO,
            &HubProjectPatch {
                sync_env: Some("b".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let r = hub
            .ingest("a", "a", &[entry(5, issue(5450, "closed"))])
            .unwrap();
        assert_eq!(r.mirror_rejected, 1);
        assert_eq!(hub.get_issue(p.id, 5450).unwrap().unwrap().state, "open");
        let r = hub
            .ingest("b", "b", &[entry(6, issue(5450, "closed"))])
            .unwrap();
        assert_eq!(r.applied, 1);
        assert_eq!(hub.get_issue(p.id, 5450).unwrap().unwrap().state, "closed");
    }

    /// As sprints vêm no `issue_mirror` e saem na árvore do hub; a linha de
    /// um ambiente anterior (sem `sprints`) entra com a lista vazia.
    #[test]
    fn espelho_com_sprints_e_de_ambiente_anterior() {
        let hub = hub_jira();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let sprint = ct_core::Sprint {
            id: 2273,
            name: "Sprint 48".into(),
            state: ct_core::SprintState::Active,
            board_id: Some(402),
            start_date: Some(1),
            end_date: Some(2),
            complete_date: None,
        };
        let mut com = issue(5450, "open");
        if let SyncChange::IssueMirror(m) = &mut com {
            m.issue.sprints = vec![sprint.clone()];
        }
        let mut v = serde_json::to_value(issue(5451, "open")).unwrap();
        let antiga = v
            .pointer_mut("/data/issue")
            .unwrap()
            .as_object_mut()
            .unwrap();
        assert!(antiga.remove("sprints").is_some());
        let sem: SyncChange = serde_json::from_value(v).unwrap();
        let r = hub
            .ingest("a", "a", &[entry(1, com), entry(2, sem)])
            .unwrap();
        assert_eq!(r.applied, 2);
        let p = project(&hub);
        assert_eq!(
            hub.get_issue(p.id, 5450).unwrap().unwrap().sprints,
            vec![sprint.clone()]
        );
        assert!(hub
            .get_issue(p.id, 5451)
            .unwrap()
            .unwrap()
            .sprints
            .is_empty());
        let tree = hub.tree(OWNER, REPO).unwrap().unwrap();
        let all: Vec<&IssueRow> = tree
            .roots
            .iter()
            .flat_map(|n| std::iter::once(&n.issue).chain(n.children.iter().map(|c| &c.issue)))
            .collect();
        let i = all.iter().find(|i| i.gh_number == 5450).unwrap();
        assert_eq!(i.sprints, vec![sprint]);
    }

    /// Os metadados vêm no `issue_mirror` e saem na árvore do hub; a linha
    /// de um ambiente anterior (sem `meta`) entra com a lista vazia.
    #[test]
    fn espelho_com_metadados_e_de_ambiente_anterior() {
        let hub = hub_jira();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let meta = vec![
            crate::IssueMeta {
                field: "status".into(),
                label: "Situação".into(),
                value: "Em andamento".into(),
            },
            crate::IssueMeta {
                field: "assignee".into(),
                label: "Responsável".into(),
                value: "Fulano".into(),
            },
        ];
        let mut com = issue(5450, "open");
        if let SyncChange::IssueMirror(m) = &mut com {
            m.issue.meta = meta.clone();
        }
        let mut v = serde_json::to_value(issue(5451, "open")).unwrap();
        let antiga = v
            .pointer_mut("/data/issue")
            .unwrap()
            .as_object_mut()
            .unwrap();
        assert!(antiga.remove("meta").is_some());
        let sem: SyncChange = serde_json::from_value(v).unwrap();
        let r = hub
            .ingest("a", "a", &[entry(1, com), entry(2, sem)])
            .unwrap();
        assert_eq!(r.applied, 2);
        let p = project(&hub);
        assert_eq!(hub.get_issue(p.id, 5450).unwrap().unwrap().meta, meta);
        assert!(hub.get_issue(p.id, 5451).unwrap().unwrap().meta.is_empty());
        let tree = hub.tree(OWNER, REPO).unwrap().unwrap();
        let all: Vec<&IssueRow> = tree
            .roots
            .iter()
            .flat_map(|n| std::iter::once(&n.issue).chain(n.children.iter().map(|c| &c.issue)))
            .collect();
        let i = all.iter().find(|i| i.gh_number == 5450).unwrap();
        assert_eq!(i.meta, meta);
    }

    /// `issue_mirror` com `removed` (fora do JQL): o hub apaga a issue, a
    /// não ser que tenha work item (de qualquer ambiente).
    #[test]
    fn remocao_do_espelho_respeita_o_work_item_do_hub() {
        let hub = hub_jira();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let p = project(&hub);
        hub.ingest(
            "a",
            "a",
            &[entry(1, issue(5450, "open")), entry(2, issue(5451, "open"))],
        )
        .unwrap();
        hub.ensure_work_item(OWNER, REPO, 5451).unwrap();
        let removed = |n: i64| {
            let mut c = issue(n, "open");
            if let SyncChange::IssueMirror(m) = &mut c {
                m.removed = true;
            }
            c
        };
        // O campo só vai no JSON quando é verdadeiro (o hub anterior ignora).
        let v = serde_json::to_value(issue(1, "open")).unwrap();
        assert!(v["data"].get("removed").is_none());
        assert_eq!(
            serde_json::to_value(removed(1)).unwrap()["data"]["removed"],
            true
        );
        let r = hub
            .ingest(
                "a",
                "a",
                &[entry(3, removed(5450)), entry(4, removed(5451))],
            )
            .unwrap();
        assert_eq!(r.applied, 2);
        assert!(hub.get_issue(p.id, 5450).unwrap().is_none());
        assert!(hub.get_issue(p.id, 5451).unwrap().is_some());
        // De outro ambiente, nada muda.
        hub.ingest("a", "a", &[entry(5, issue(5450, "open"))])
            .unwrap();
        hub.ingest("b", "b", &[entry(1, removed(5450))]).unwrap();
        assert!(hub.get_issue(p.id, 5450).unwrap().is_some());
    }

    #[test]
    fn espelho_de_projeto_github_e_descartado() {
        let hub = hub_com_conexoes();
        hub.add_project(&novo()).unwrap();
        hub.ingest("a", "a", &[]).unwrap();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let r = hub.ingest("a", "a", &[entry(1, issue(1, "open"))]).unwrap();
        assert_eq!((r.applied, r.mirror_rejected), (0, 1));
    }

    /// Rastreador GitLab (#463): como no Jira, a primeira atribuição vira o
    /// ambiente de sync, e só o espelho dele entra no hub (issue, remoção e
    /// prontidão).
    #[test]
    fn espelho_de_projeto_gitlab_vem_do_ambiente_de_sync() {
        let hub = hub_com_conexoes();
        hub.add_project_with(&novo(), &gitlab_gitlab()).unwrap();
        for e in ["a", "b"] {
            hub.ingest(e, e, &[]).unwrap();
        }
        assert!(hub.add_assignment(OWNER, REPO, "a", None).unwrap().sync_env);
        assert!(!hub.add_assignment(OWNER, REPO, "b", None).unwrap().sync_env);
        let p = project(&hub);
        assert_eq!(p.sync_env_id.as_deref(), Some("a"));
        let ep = Some(hub.config_epoch().unwrap());
        assert!(hub.env_config("a", None, ep).unwrap().projects.unwrap()[0].sync);

        let lote = vec![
            entry(1, issue(12, "open")),
            entry(2, status(Some(30), None)),
        ];
        let r = hub.ingest("b", "b", &lote).unwrap();
        assert_eq!((r.applied, r.mirror_rejected), (0, 2));
        let r = hub.ingest("a", "a", &lote).unwrap();
        assert_eq!((r.applied, r.mirror_rejected), (2, 0));
        assert!(hub.get_issue(p.id, 12).unwrap().is_some());
        assert!(hub.tracker_status(p.id).unwrap().is_some());
        let mut removed = issue(12, "open");
        if let SyncChange::IssueMirror(m) = &mut removed {
            m.removed = true;
        }
        hub.ingest("a", "a", &[entry(3, removed)]).unwrap();
        assert!(hub.get_issue(p.id, 12).unwrap().is_none());

        // A troca do ambiente de sync vale também.
        hub.update_project(
            OWNER,
            REPO,
            &HubProjectPatch {
                sync_env: Some("b".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(project(&hub).sync_env_id.as_deref(), Some("b"));
    }

    /// Critério de aceite da #464: o épico (label) e as sub-issues (itens
    /// filhos) do espelho GitLab formam a árvore do projeto no hub.
    #[test]
    fn epico_e_sub_issues_do_gitlab_na_arvore_do_projeto() {
        let hub = hub_com_conexoes();
        hub.add_project_with(&novo(), &gitlab_gitlab()).unwrap();
        hub.ingest("a", "a", &[]).unwrap();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let row = |n: i64, parent: Option<i64>, subs: bool| {
            let mut c = issue(n, "open");
            if let SyncChange::IssueMirror(m) = &mut c {
                m.issue.parent_number = parent;
                m.issue.has_sub_issues = subs;
            }
            c
        };
        let lote = vec![
            entry(1, row(1, None, true)),
            entry(2, row(2, Some(1), false)),
            entry(3, row(3, Some(1), false)),
            entry(4, row(4, None, true)),
        ];
        assert_eq!(hub.ingest("a", "a", &lote).unwrap().applied, 4);
        let tree = hub.tree(OWNER, REPO).unwrap().unwrap();
        let roots: Vec<(i64, bool, Vec<i64>)> = tree
            .roots
            .iter()
            .map(|n| {
                let kids = n.children.iter().map(|c| c.issue.gh_number).collect();
                (n.issue.gh_number, n.issue.has_sub_issues, kids)
            })
            .collect();
        assert_eq!(roots, vec![(1, true, vec![2, 3]), (4, true, vec![])]);
    }

    /// Sala de controle do GitLab + GitLab (#466): o MR do ambiente de sync
    /// aparece com o título e a referência da issue do GitLab.
    #[test]
    fn sala_de_controle_mostra_o_mr_do_projeto_gitlab() {
        let hub = hub_com_conexoes();
        hub.add_project_with(&novo(), &gitlab_gitlab()).unwrap();
        hub.ingest("a", "a", &[]).unwrap();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let lote = vec![entry(1, issue(12, "open")), entry(2, mr(12, 30))];
        assert_eq!(hub.ingest("a", "a", &lote).unwrap().applied, 2);
        let cr = hub.control_room_projects(1).unwrap();
        let p = &cr.projects[0];
        assert_eq!(
            (p.tracker, p.forge),
            (ct_core::TrackerKind::Gitlab, ct_core::ForgeKind::Gitlab)
        );
        assert_eq!(p.prs.len(), 1, "{p:?}");
        let pr = &p.prs[0];
        assert_eq!((pr.number, pr.issue), (30, 12));
        assert_eq!(pr.issue_ref, "grupo/projeto/app#12");
        assert!(pr.title.is_some(), "{pr:?}");
    }

    #[test]
    fn exclusao_e_recadastro_limpam_o_espelho_e_o_ambiente_de_sync() {
        let hub = hub_jira();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        hub.ingest("a", "a", &[entry(1, status(Some(30), None))])
            .unwrap();
        let id = project(&hub).id;
        hub.delete_project(OWNER, REPO).unwrap();
        assert!(hub.tracker_status(id).unwrap().is_none());
        let sync: Option<String> = hub
            .conn
            .query_row("SELECT sync_env_id FROM project WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(sync, None);
        // Recadastro como GitHub não herda o Jira.
        let p = hub.add_project(&novo()).unwrap().project;
        assert_eq!(p.tracker, TrackerConfig::Github(Default::default()));
    }

    fn sinais(hub: &Hub, now: i64) -> Vec<crate::HealthSignal> {
        hub.health(
            &HealthThresholds::default(),
            60,
            &HealthFilter::default(),
            now,
        )
        .unwrap()
        .signals
        .into_iter()
        .filter(|s| s.repo.as_deref() == Some(REPO))
        .collect()
    }

    #[test]
    fn saude_avisa_sem_ambiente_de_sync_com_erro_e_com_sync_parado() {
        let hub = hub_jira();
        let created = project(&hub).created_at;
        // Sem ambiente de sync: aviso, mesmo recém-cadastrado, e nunca o do GitHub.
        let s = sinais(&hub, created + MIN);
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(
            (s[0].kind, s[0].severity),
            (HealthKind::RastreadorSemSync, Severity::Aviso)
        );
        assert!(s[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("sem ambiente de sync"));

        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let t0 = ct_core::now_ms();
        let ok = |at: i64| {
            SyncChange::TrackerStatus(TrackerStatusChange {
                owner: OWNER.into(),
                repo: REPO.into(),
                last_attempt_at: at,
                last_ok_at: Some(at),
                last_error: None,
                failures: 0,
                failing_since: None,
                readiness: TrackerReadiness::default(),
            })
        };
        hub.ingest("a", "a", &[entry(1, ok(t0))]).unwrap();
        // Sync em dia: nenhum sinal.
        assert!(sinais(&hub, t0 + MIN).is_empty());
        // Sync parado: aviso depois de 15 min e crítico depois de 24 h, com o
        // ambiente fora do ar citado.
        let s = sinais(&hub, t0 + 20 * MIN);
        assert_eq!(s[0].severity, Severity::Aviso);
        let d = s[0].detail.as_deref().unwrap();
        assert!(
            d.contains("ambiente de sync a") && d.contains("sem falar com o hub"),
            "{d}"
        );
        assert_eq!(s[0].env.as_deref(), Some("a"));
        assert_eq!(
            sinais(&hub, t0 + 25 * 60 * MIN)[0].severity,
            Severity::Critico
        );

        // Erro no último ciclo, mesmo recente: aviso com o motivo.
        hub.ingest(
            "a",
            "a",
            &[entry(
                2,
                status(None, Some("comando de credencial do Jira falhou (saída 2)")),
            )],
        )
        .unwrap();
        hub.conn
            .execute("UPDATE sync_state SET last_ok_at = ?1", [t0])
            .unwrap();
        let s = sinais(&hub, t0 + MIN);
        assert_eq!(
            (s[0].kind, s[0].severity),
            (HealthKind::RastreadorSemSync, Severity::Aviso)
        );
        assert!(s[0].detail.as_deref().unwrap().contains("saída 2"), "{s:?}");

        // O ambiente de sync some (atribuição removida): volta o aviso.
        hub.remove_assignment(OWNER, REPO, "a").unwrap();
        let s = sinais(&hub, t0 + MIN);
        assert!(s[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("sem ambiente de sync"));
    }

    /// Saúde do GitLab + GitLab (#466): o sinal é o do rastreador lido pelo
    /// ambiente (nunca o `github_sem_sync`), e o detalhe sem ambiente de sync
    /// fala só do GitLab.
    #[test]
    fn saude_do_projeto_gitlab_e_a_do_ambiente_de_sync() {
        let hub = hub_com_conexoes();
        hub.add_project_with(&novo(), &gitlab_gitlab()).unwrap();
        let created = project(&hub).created_at;
        let s = sinais(&hub, created + MIN);
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(
            (s[0].kind, s[0].severity),
            (HealthKind::RastreadorSemSync, Severity::Aviso)
        );
        let d = s[0].detail.as_deref().unwrap();
        assert!(
            d.contains("sem ambiente de sync") && d.contains("alcance o GitLab,"),
            "{d}"
        );
        assert!(!d.contains("Jira"), "{d}");

        hub.ingest("a", "a", &[]).unwrap();
        hub.add_assignment(OWNER, REPO, "a", None).unwrap();
        let t0 = ct_core::now_ms();
        hub.ingest("a", "a", &[entry(1, status(Some(t0), None))])
            .unwrap();
        assert!(sinais(&hub, t0 + MIN).is_empty());
        let s = sinais(&hub, t0 + 20 * MIN);
        assert_eq!(
            (s.len(), s[0].kind),
            (1, HealthKind::RastreadorSemSync),
            "{s:?}"
        );
        assert!(s[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("ambiente de sync a"));
    }
}
