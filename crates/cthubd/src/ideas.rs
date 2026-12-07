//! Decisão das ideias das Discussions (#128): `hub.ideas.get|decide`. Aprovar
//! cria a issue e comenta na discussion; rejeitar comenta o motivo e fecha a
//! discussion. O primeiro passo grava a decisão no `hub.db`. Se o segundo
//! falhar, repetir a mesma decisão faz só ele. Síncrono, com o lock do
//! `hub.db` solto durante a rede.

use crate::github::HubGithub;
use ct_core::{now_ms, ProposalState};
use ct_gh::{ideas, GhClient, GhError};
use ct_hub_store::{HubIdea, HubProject};
use serde::Serialize;

/// Limites do GitHub para a issue, em caracteres (o do corpo, com folga
/// para o link da discussion).
const TITLE_MAX: usize = 256;
const BODY_MAX: usize = 65_000;
const NOTE_MAX: usize = 10_000;

/// `hub.ideas.get`: o texto da discussion, lido na hora, para editar antes
/// de aprovar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HubIdeaText {
    pub title: String,
    /// Markdown.
    pub body: String,
    /// Rótulo de aprovação que a issue vai receber; `None` = desligado.
    pub label: Option<String>,
}

/// A decisão do usuário.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Approve { title: String, body: String },
    Reject { note: String },
}

impl Decision {
    /// Textos sem espaços nas pontas, dentro dos limites.
    fn checked(self) -> Result<Decision, String> {
        let check = |what: &str, v: String, max: usize| {
            let v = v.trim().to_string();
            match v.chars().count() {
                0 => Err(format!("{what} é obrigatório")),
                n if n > max => Err(format!("{what}: no máximo {max} caracteres")),
                _ => Ok(v),
            }
        };
        Ok(match self {
            Decision::Approve { title, body } => Decision::Approve {
                title: check("o título da issue", title, TITLE_MAX)?,
                body: check("o corpo da issue", body, BODY_MAX)?,
            },
            Decision::Reject { note } => Decision::Reject {
                note: check("o motivo da rejeição", note, NOTE_MAX)?,
            },
        })
    }

    fn state(&self) -> ProposalState {
        match self {
            Decision::Approve { .. } => ProposalState::Aprovada,
            Decision::Reject { .. } => ProposalState::Rejeitada,
        }
    }
}

impl HubGithub {
    fn idea(&self, id: i64) -> Result<(HubIdea, HubProject), String> {
        self.hub()
            .lock()
            .idea(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "a ideia não está mais aberta".to_string())
    }

    pub fn idea_text(&self, id: i64) -> Result<HubIdeaText, String> {
        let (idea, project) = self.idea(id)?;
        let t = ideas::read(
            &self.client_for(&project),
            &idea.owner,
            &idea.repo,
            idea.number,
        )
        .map_err(|e| format!("a discussion não foi lida: {e}"))?;
        Ok(HubIdeaText {
            title: t.title,
            body: t.body,
            label: project.approval.active_label().map(String::from),
        })
    }

    /// Aprova ou rejeita. `Err` = nada foi decidido. Com a decisão gravada,
    /// a falha do segundo passo vem em `HubIdea.error`, com `incomplete`.
    pub fn decide_idea(&self, id: i64, decision: Decision) -> Result<HubIdea, String> {
        // Uma por vez: dois cliques não criam duas issues.
        let _one = self.deciding();
        let (idea, project) = self.idea(id)?;
        let db = |e: ct_ledger::LedgerError| e.to_string();
        let resume = idea.incomplete && idea.state == decision.state();
        if !resume && idea.state != ProposalState::Pendente {
            return Err(format!("a ideia já está {}", idea.state));
        }
        let decision = if resume {
            decision
        } else {
            decision.checked()?
        };
        if let Some(why) = self
            .hub()
            .lock()
            .ideas_blocked(&project, now_ms())
            .map_err(db)?
        {
            return Err(why);
        }
        let api = self.client_for(&project);
        let (o, r) = (idea.owner.as_str(), idea.repo.as_str());
        let now = match ideas::read(&api, o, r, idea.number) {
            Ok(t) => t,
            Err(GhError::Http { status: 404, .. }) if !resume => {
                self.hub().lock().drop_idea(id).map_err(db)?;
                return Err("a discussion não existe mais no GitHub".into());
            }
            Err(e) => return Err(format!("a discussion não foi lida: {e}")),
        };
        if now.closed && !resume {
            self.hub().lock().drop_idea(id).map_err(db)?;
            return Err("a discussion já foi fechada no GitHub".into());
        }
        let mut warning = None;
        let second = match decision {
            Decision::Approve { title, body } => {
                let (number, url) = match (idea.issue_number, idea.issue_url) {
                    (Some(n), Some(u)) => (n, u),
                    _ => {
                        let label = project.approval.active_label();
                        let issue = ideas::create_issue(
                            &api,
                            o,
                            r,
                            &title,
                            &with_origin(&body, &idea.url),
                            label,
                        )
                        .map_err(|e| self.first_failed(&project, "a issue não foi criada", e))?;
                        self.hub()
                            .lock()
                            .idea_approved(id, &issue, now_ms())
                            .map_err(|e| {
                                format!("issue #{} criada, mas não gravada: {e}", issue.number)
                            })?;
                        if !issue.labeled {
                            warning = Some(format!(
                                "a issue foi criada sem o rótulo {}",
                                label.unwrap_or_default()
                            ));
                        }
                        (issue.number, issue.url)
                    }
                };
                ideas::comment(
                    &api,
                    &now.node_id,
                    &format!("Ideia aprovada: virou a issue [#{number}]({url})."),
                )
                .map_err(|e| self.failed(&project, "o comentário não foi publicado", e))
            }
            Decision::Reject { note } => {
                if !resume {
                    comment_rejection(&api, &now.node_id, &note).map_err(|e| {
                        self.first_failed(&project, "o comentário não foi publicado", e)
                    })?;
                    self.hub()
                        .lock()
                        .idea_rejected(id, &note, now_ms())
                        .map_err(db)?;
                }
                if now.closed {
                    Ok(())
                } else {
                    ideas::close(&api, &now.node_id)
                        .map_err(|e| self.failed(&project, "a discussion não foi fechada", e))
                }
            }
        };
        let error = match (&warning, &second) {
            (Some(w), Err(e)) => Some(format!("{w}; {e}")),
            (Some(w), Ok(())) => Some(w.clone()),
            (None, Err(e)) => Some(e.clone()),
            (None, Ok(())) => None,
        };
        self.hub()
            .lock()
            .idea_finished(id, second.is_ok(), error.as_deref())
            .map_err(db)?;
        Ok(self.idea(id)?.0)
    }

    /// Mensagem da falha de uma escrita. A falta de permissão também
    /// bloqueia as próximas decisões do projeto.
    fn failed(&self, project: &HubProject, what: &str, e: GhError) -> String {
        // No REST, o token clássico sem escopo recebe `404`.
        if let GhError::Http {
            status: 403 | 404,
            message,
        } = &e
        {
            let why = format!(
                "o GitHub recusou a escrita: o token precisa de Issues e Discussions com leitura \
                 e escrita ({message})"
            );
            if let Err(e) = self.hub().lock().deny_ideas(project.id, &why, now_ms()) {
                tracing::warn!(
                    "ideias: bloqueio do projeto {} não gravado: {e}",
                    project.id
                );
            }
            return format!("{what}: {why}");
        }
        format!("{what}: {e}")
    }

    /// [`Self::failed`] no primeiro passo. Sem resposta do GitHub, a escrita
    /// pode ter sido feita: repetir às cegas a duplicaria.
    fn first_failed(&self, project: &HubProject, what: &str, e: GhError) -> String {
        match e {
            GhError::Network(m) => format!(
                "sem resposta do GitHub ({m}); confira lá se a escrita foi feita antes de repetir"
            ),
            e => self.failed(project, what, e),
        }
    }
}

fn comment_rejection(api: &GhClient, node_id: &str, note: &str) -> Result<(), GhError> {
    ideas::comment(api, node_id, &format!("Ideia não aceita.\n\n{note}"))
}

/// O corpo da issue com o link para a discussion no fim.
fn with_origin(body: &str, url: &str) -> String {
    format!("{body}\n\n---\nOrigem: {url}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_gh::fake::FakeGitHub;
    use ct_gh::sync::{closed_since, issues_path};
    use ct_gh::GhConfig;
    use ct_hub_store::{Hub, HubIdeas, NewHubProject, SharedHub};
    use serde_json::{json, Value};

    const TOKEN: &str = "ghp_ficticio";
    const ISSUES: &str = "/repos/acme/acme-web/issues";

    struct T {
        gh: FakeGitHub,
        sync: HubGithub,
        hub: SharedHub,
    }

    fn repo(push: bool) -> Value {
        json!({ "name": "acme-web", "owner": { "login": "acme" }, "has_discussions": true,
                "has_issues": true, "private": false, "permissions": { "push": push } })
    }

    fn discussion(n: i64, votes: i64, reason: Option<&str>) -> Value {
        json!({ "number": n, "title": format!("Ideia {n}"),
                "url": format!("https://github.com/acme/acme-web/discussions/{n}"),
                "bodyText": "Texto", "upvoteCount": votes, "stateReason": reason,
                "createdAt": "2026-10-15T10:00:00Z", "author": { "login": "fulano" },
                "comments": { "totalCount": 2 } })
    }

    fn forbidden() -> Value {
        json!({ "data": null, "errors": [{ "type": "FORBIDDEN",
                "message": "Resource not accessible by personal access token" }] })
    }

    impl T {
        /// Projeto `acme/acme-web` com as ideias 7 (2 votos) e 8 (5 votos).
        fn new() -> T {
            let gh = FakeGitHub::start(TOKEN);
            let client =
                GhClient::new(GhConfig::new(&gh.url(), "/bin/false").with_token(TOKEN.into()));
            // O cliente do projeto pede o token à conexão dele.
            let hub = Hub::open_in_memory().unwrap();
            hub.add_project(&NewHubProject {
                owner: "acme".into(),
                repo: "acme-web".into(),
                name: "acme-web".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap();
            hub.add_connection(&ct_hub_store::NewConnection {
                name: "github".into(),
                kind: ct_core::provider::ProviderKind::Github,
                endpoint: String::new(),
                credential: ct_core::provider::CredentialSource::Command {
                    cmd: format!("printf '{TOKEN}\\n'"),
                },
                options: json!({}),
            })
            .unwrap();
            let hub = SharedHub::new(hub);
            let (events, _) = tokio::sync::broadcast::channel(16);
            let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
            gh.set_scopes("gist, public_repo");
            gh.set("/repos/acme/acme-web", repo(true));
            gh.set(&issues_path("acme", "acme-web", "open", None), json!([]));
            gh.set(
                &issues_path("acme", "acme-web", "closed", Some(&closed_since(now_ms()))),
                json!([]),
            );
            gh.set_graphql(
                json!({ "categories": 25 }),
                json!({ "data": { "repository": { "discussionCategories": { "nodes": [
                    { "id": "C_geral", "slug": "general" }, { "id": "C_ideias", "slug": "ideas" },
                ] } } } }),
            );
            let t = T { gh, sync, hub };
            t.open(vec![discussion(7, 2, None), discussion(8, 5, None)]);
            for n in [7, 8] {
                t.text(n, false);
                for vars in [
                    json!({ "discussion": format!("D_{n}") }),
                    json!({ "discussion": format!("D_{n}"), "reason": "OUTDATED" }),
                ] {
                    t.gh.set_graphql(vars, json!({ "data": { "ok": {} } }));
                }
            }
            t.gh.set(
                ISSUES,
                json!({ "number": 90, "html_url": "https://github.com/acme/acme-web/issues/90",
                        "labels": [{ "name": "Aprovada" }] }),
            );
            t.sync();
            t
        }

        fn open(&self, nodes: Vec<Value>) {
            self.gh.set_graphql(
                json!({ "category": "C_ideias" }),
                json!({ "data": { "repository": { "discussions": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes,
                } } } }),
            );
        }

        fn text(&self, n: i64, closed: bool) {
            self.gh.set_graphql(
                json!({ "number": n }),
                json!({ "data": { "repository": { "discussion": {
                    "id": format!("D_{n}"), "title": format!("Ideia {n}"), "body": "**Texto**",
                    "closed": closed,
                } } } }),
            );
        }

        fn sync(&self) {
            let id = self.hub.lock().list_projects().unwrap()[0].id;
            let r = self.sync.sync_now(id);
            assert!(r.ok, "{r:?}");
        }

        fn list(&self) -> HubIdeas {
            self.hub.lock().ideas(now_ms()).unwrap()
        }

        fn id(&self, n: i64) -> i64 {
            let l = self.list();
            l.ideas.iter().find(|i| i.number == n).expect("ideia").id
        }

        fn approve(&self, n: i64) -> Result<HubIdea, String> {
            self.sync.decide_idea(
                self.id(n),
                Decision::Approve {
                    title: " Título editado ".into(),
                    body: "Corpo editado".into(),
                },
            )
        }

        fn reject(&self, n: i64, note: &str) -> Result<HubIdea, String> {
            self.sync
                .decide_idea(self.id(n), Decision::Reject { note: note.into() })
        }

        /// Issues criadas.
        fn issues(&self) -> Vec<Value> {
            let posted = self.gh.posted().into_iter();
            posted
                .filter(|(p, _)| p == ISSUES)
                .map(|(_, b)| b)
                .collect()
        }

        /// Escritas nas discussions: o comentário, ou `fechar`.
        fn writes(&self) -> Vec<String> {
            let calls = self.gh.graphql_calls().into_iter();
            calls
                .filter(|v| v.get("discussion").is_some())
                .map(|v| v["comment"].as_str().unwrap_or("fechar").to_string())
                .collect()
        }
    }

    #[test]
    fn sync_le_as_ideias_com_votos_e_tira_as_fechadas() {
        let t = T::new();
        let l = t.list();
        let got: Vec<_> = l.ideas.iter().map(|i| (i.number, i.votes)).collect();
        assert_eq!(got, [(8, 5), (7, 2)]);
        assert_eq!(l.ideas[0].author.as_deref(), Some("fulano"));
        assert!(l.sources.is_empty(), "{l:?}");

        // Dentro do intervalo, o ciclo periódico não lê de novo.
        t.open(vec![discussion(8, 6, None)]);
        t.sync.sync_all().unwrap();
        assert_eq!(t.list(), l);
        t.sync();
        let got: Vec<_> = t.list().ideas.iter().map(|i| (i.number, i.votes)).collect();
        assert_eq!(got, [(8, 6)]);

        // A falha da leitura aparece e não apaga nada.
        t.gh.set_graphql(json!({ "category": "C_ideias" }), forbidden());
        t.sync();
        let l = t.list();
        assert_eq!(l.ideas.len(), 1);
        assert!(l.sources[0].error.is_some(), "{l:?}");

        // Discussions desligadas: nenhuma ideia, sem aviso.
        t.gh.set("/repos/acme/acme-web", json!({ "has_discussions": false }));
        t.sync();
        let l = t.list();
        assert!(l.ideas.is_empty() && l.sources.is_empty(), "{l:?}");
    }

    #[test]
    fn aprovar_cria_a_issue_com_rotulo_e_link_e_comenta() {
        let t = T::new();
        let text = t.sync.idea_text(t.id(7)).unwrap();
        assert_eq!(text.body, "**Texto**");
        assert_eq!(text.label.as_deref(), Some("aprovada"));

        let i = t.approve(7).unwrap();
        assert_eq!(i.state, ProposalState::Aprovada);
        assert_eq!((i.issue_number, i.incomplete), (Some(90), false));
        assert_eq!(i.error, None);
        assert_eq!(
            t.issues(),
            [json!({
                "title": "Título editado",
                "body": "Corpo editado\n\n---\nOrigem: https://github.com/acme/acme-web/discussions/7",
                "labels": ["aprovada"],
            })]
        );
        assert_eq!(
            t.writes(),
            ["Ideia aprovada: virou a issue [#90](https://github.com/acme/acme-web/issues/90)."]
        );

        // A discussion segue aberta, e a ideia não volta a pendente.
        t.sync();
        assert!(t.approve(7).unwrap_err().contains("já está aprovada"));
        assert_eq!(t.issues().len(), 1);
    }

    #[test]
    fn rejeitar_comenta_o_motivo_e_fecha() {
        let t = T::new();
        assert!(t.reject(7, "  ").unwrap_err().contains("motivo"));
        assert!(t.writes().is_empty());
        let i = t.reject(7, "Fora do escopo.").unwrap();
        assert_eq!(i.state, ProposalState::Rejeitada);
        assert!(!i.incomplete);
        assert_eq!(
            t.writes(),
            ["Ideia não aceita.\n\nFora do escopo.", "fechar"]
        );
        assert!(t.issues().is_empty());

        // Reaberta no GitHub, volta a ser decidida.
        t.open(vec![discussion(7, 3, Some("REOPENED"))]);
        t.sync();
        let l = t.list();
        assert_eq!(l.ideas[0].state, ProposalState::Pendente);
        assert_eq!(l.ideas[0].decision_note, None);
    }

    /// A issue já criada não se repete: a segunda tentativa só comenta.
    #[test]
    fn falha_no_segundo_passo_completa_depois() {
        let t = T::new();
        t.gh.set_graphql(json!({ "discussion": "D_7" }), forbidden());
        let i = t.approve(7).unwrap();
        assert!(i.incomplete && i.issue_number == Some(90), "{i:?}");
        assert!(i.error.unwrap().contains("comentário"));
        // A recusa por permissão bloqueia o projeto até um sync pedido.
        assert!(t.list().sources[0].blocked.is_some());
        assert!(t.reject(8, "Não.").unwrap_err().contains("Discussions"));
        assert!(t.reject(7, "Não.").unwrap_err().contains("já está"));

        t.gh.set_graphql(json!({ "discussion": "D_7" }), json!({ "data": {} }));
        t.sync();
        assert!(t.list().sources.is_empty());
        let i = t
            .sync
            .decide_idea(
                t.id(7),
                Decision::Approve {
                    title: String::new(),
                    body: String::new(),
                },
            )
            .unwrap();
        assert!(!i.incomplete && i.error.is_none(), "{i:?}");
        assert_eq!(t.issues().len(), 1);

        // O mesmo na rejeição: o comentário não se repete.
        let close = json!({ "discussion": "D_8", "reason": "OUTDATED" });
        t.gh.set_graphql(
            close.clone(),
            json!({ "errors": [{ "message": "instável" }] }),
        );
        assert!(t.reject(8, "Não.").unwrap().incomplete);
        t.gh.set_graphql(close, json!({ "data": {} }));
        assert!(!t.reject(8, "").unwrap().incomplete);
        let n = t
            .writes()
            .iter()
            .filter(|w| w.contains("não aceita"))
            .count();
        assert_eq!(n, 1);
    }

    #[test]
    fn sem_escrita_a_decisao_e_recusada_com_o_motivo() {
        let t = T::new();
        t.gh.set("/repos/acme/acme-web", repo(false));
        t.sync();
        let why = t.list().sources[0].blocked.clone().unwrap();
        assert!(why.contains("Write"), "{why}");
        assert_eq!(t.approve(7).unwrap_err(), why);

        t.gh.set("/repos/acme/acme-web", repo(true));
        t.gh.set_scopes("gist");
        t.sync();
        assert!(t.approve(7).unwrap_err().contains("public_repo"));
        assert!(t.issues().is_empty() && t.writes().is_empty());
    }

    /// O formulário aberto numa ideia que saiu não decide a que entrou depois.
    #[test]
    fn id_de_ideia_que_saiu_nao_passa_para_outra() {
        let t = T::new();
        let old = t.list().ideas.iter().map(|i| i.id).max().unwrap();
        t.open(vec![]);
        t.sync();
        t.text(9, false);
        t.open(vec![discussion(9, 1, None)]);
        t.sync();
        assert!(t.id(9) > old);
        let e = t
            .sync
            .decide_idea(old, Decision::Reject { note: "x".into() });
        assert!(e.unwrap_err().contains("não está mais aberta"));
        assert!(t.writes().is_empty());
    }

    #[test]
    fn fechada_no_github_sai_e_sem_rotulo_avisa() {
        let t = T::new();
        t.text(7, true);
        assert!(t.approve(7).unwrap_err().contains("já foi fechada"));
        assert_eq!(t.list().ideas.len(), 1);
        assert!(t.issues().is_empty());

        t.gh.set(
            ISSUES,
            json!({ "number": 91, "html_url": "u", "labels": [] }),
        );
        let i = t.approve(8).unwrap();
        assert!(!i.incomplete);
        assert!(i.error.unwrap().contains("sem o rótulo aprovada"));
    }
}
