//! Troca do repositório de um projeto GitHub já cadastrado (#423), para
//! quando ele é renomeado ou transferido no GitHub: a linha de `project`
//! mantém o `id` (e com ele o histórico) e ganha `key`, `gh_owner` e
//! `gh_repo` novos. O nome anterior fica em `project_alias`: o que um
//! ambiente ainda desatualizado enviar com ele entra neste projeto, e o
//! `GET /sync/config` o informa em `previous`, para o ambiente levar a linha
//! local junto.

use super::{Hub, HubProject, HubSession};
use crate::sync::project_key;
use crate::{LedgerError, Result, SyncChange};
use ct_core::{now_ms, ForgeKind, TrackerKind};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use std::borrow::Cow;

/// Resposta de `hub.projects.rename`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ProjectRenamed {
    pub project: HubProject,
    /// `config_rev` da troca.
    pub rev: i64,
    /// `owner/repo` anterior.
    pub previous: String,
    /// Linhas em quarentena do nome novo, reaplicadas neste projeto.
    pub reapplied: usize,
    /// O que a pessoa precisa saber da pasta de docs; `None` = nada.
    pub docs_note: Option<String>,
}

impl Hub {
    /// Nomes anteriores do repositório do projeto (`owner/repo`,
    /// minúsculas), do mais recente ao mais antigo.
    pub fn project_aliases(&self, project_id: i64) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT key FROM project_alias WHERE project_id = ?1 ORDER BY rev DESC")?;
        let rows = stmt.query_map([project_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Solta o nome anterior `key` para outro projeto usar. Recusa enquanto
    /// um ambiente atribuído ao dono dele não relatou a troca: o que está no
    /// outbox desse ambiente iria para o projeto errado.
    pub(crate) fn release_alias(&self, key: &str) -> Result<()> {
        let alias: Option<(i64, i64, String)> = self
            .conn
            .query_row(
                "SELECT a.project_id, a.rev, p.gh_owner || '/' || p.gh_repo
                 FROM project_alias a JOIN project p ON p.id = a.project_id WHERE a.key = ?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((project_id, rev, owner)) = alias else {
            return Ok(());
        };
        let late: Vec<String> = self
            .project_assignments(project_id)?
            .into_iter()
            .filter(|a| a.applied_rev.unwrap_or(0) < rev)
            .map(|a| a.env_name)
            .collect();
        if !late.is_empty() {
            return Err(LedgerError::Conflict(format!(
                "{key} é o nome anterior de {owner}, e ainda não receberam a troca: {}. Espere \
                 esses ambientes sincronizarem",
                late.join(", ")
            )));
        }
        self.conn
            .execute("DELETE FROM project_alias WHERE key = ?1", [key])?;
        Ok(())
    }

    /// A linha de push com o nome atual do projeto, se ela veio com um nome
    /// anterior. Como o `uid` dos eventos derivados do GitHub leva o
    /// `owner/repo`, o evento que o hub já tem com outro nome do mesmo
    /// projeto volta com o `uid` gravado, para não duplicar.
    pub(crate) fn canonical<'a>(&self, change: &'a SyncChange) -> Result<Cow<'a, SyncChange>> {
        let Some(sent) = change.repo_key() else {
            return Ok(Cow::Borrowed(change));
        };
        let target: Option<(i64, String, String)> = self
            .conn
            .query_row(
                "SELECT p.id, p.gh_owner, p.gh_repo FROM project_alias a
                 JOIN project p ON p.id = a.project_id
                 WHERE a.key = ?1
                    OR (a.project_id = (SELECT id FROM project WHERE key = ?1))
                 LIMIT 1",
                [&sent],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((id, owner, repo)) = target else {
            return Ok(Cow::Borrowed(change));
        };
        let mut out = change.clone();
        out.move_repo(&sent, &owner, &repo);
        if let SyncChange::Event(e) = &mut out {
            if e.uid.starts_with("gh:") {
                let mut names = self.project_aliases(id)?;
                names.push(project_key(&owner, &repo));
                if let Some(uid) = self.known_gh_uid(&e.uid, &names)? {
                    e.uid = uid;
                }
            }
        }
        Ok(Cow::Owned(out))
    }

    /// O `uid` com que o hub já gravou o evento `uid`, sob qualquer um dos
    /// `names` do projeto.
    fn known_gh_uid(&self, uid: &str, names: &[String]) -> Result<Option<String>> {
        let Some(mark) = names
            .iter()
            .map(|n| format!(":{n}#"))
            .find(|m| uid.contains(m.as_str()))
        else {
            return Ok(None);
        };
        for n in names {
            let other = uid.replacen(&mark, &format!(":{n}#"), 1);
            let exists: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM event WHERE uid = ?1)",
                [&other],
                |r| r.get(0),
            )?;
            if exists {
                return Ok(Some(other));
            }
        }
        Ok(None)
    }

    /// O que impede a troca agora: sessões vivas (a de release é uma delas)
    /// e execuções de épico em andamento. Vazio = nada.
    fn rename_blockers(&self, project: &HubProject) -> Result<Vec<String>> {
        let names = self.env_names()?;
        let mut out: Vec<String> = self
            .live_sessions(project.id, None)?
            .iter()
            .map(|s: &HubSession| {
                let env = names.get(&s.env_id).unwrap_or(&s.env_id);
                format!("sessão viva em {env} ({})", s.cwd)
            })
            .collect();
        out.extend(
            self.active_epic_runs()?
                .iter()
                .filter(|r| r.project_id == project.id)
                .map(|r| format!("execução do épico #{}", r.epic)),
        );
        Ok(out)
    }

    /// Troca o repositório do projeto `owner/repo` (`hub.projects.rename`)
    /// numa transação. Quem chama já conferiu no GitHub que o repositório é o
    /// mesmo. `outside` recebe o `config_rev` e faz o que vive fora do
    /// `hub.db` (docs e secrets), depois de todas as conferências e antes do
    /// commit: se falhar, nada muda aqui. Se esta função devolver erro com o
    /// `outside` já feito, quem chama desfaz.
    ///
    /// Destino cadastrado é recusado. Destino com lápide é aceito: a lápide
    /// não tem histórico, e a chave dela sai do caminho.
    pub fn rename_project(
        &self,
        owner: &str,
        repo: &str,
        new_owner: &str,
        new_repo: &str,
        outside: impl FnOnce(i64) -> std::result::Result<(), String>,
    ) -> Result<ProjectRenamed> {
        let refuse = |m: String| Err(LedgerError::Conflict(m));
        let Some(cur) = self.find_project(owner, repo)? else {
            return Err(LedgerError::NotFound(
                "projeto",
                format!("{owner}/{repo} não está no hub"),
            ));
        };
        let previous = format!("{}/{}", cur.gh_owner, cur.gh_repo);
        if cur.tracker.kind() != TrackerKind::Github || cur.forge.kind() != ForgeKind::Github {
            return refuse(format!(
                "a troca de repositório é só para projetos GitHub + GitHub, e {previous} não é"
            ));
        }
        if cur.gh_owner == new_owner && cur.gh_repo == new_repo {
            return refuse(format!("o repositório do projeto já é {previous}"));
        }
        let blockers = self.rename_blockers(&cur)?;
        if !blockers.is_empty() {
            return refuse(format!(
                "o repositório de {previous} não pode ser trocado agora: {}",
                blockers.join("; ")
            ));
        }
        let old_key = project_key(&cur.gh_owner, &cur.gh_repo);
        let key = project_key(new_owner, new_repo);
        let tx = self.conn.unchecked_transaction()?;
        let rev = self.bump_config_rev()?;
        if key != old_key {
            let target: Option<(i64, String, Option<i64>)> = self
                .conn
                .query_row(
                    "SELECT id, name, deleted_at FROM project WHERE key = ?1",
                    [&key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match target {
                Some((_, name, None)) => {
                    return refuse(format!(
                        "{new_owner}/{new_repo} já está cadastrado no hub como {name}"
                    ))
                }
                // `~` não existe em nome de repositório: a chave não volta a
                // casar com nada.
                Some((id, _, Some(_))) => {
                    self.conn.execute(
                        "UPDATE project SET key = key || '~' || id WHERE id = ?1",
                        [id],
                    )?;
                }
                None => {}
            }
            // Voltar a um nome que já foi deste projeto: deixa de ser apelido.
            self.conn.execute(
                "DELETE FROM project_alias WHERE key = ?1 AND project_id = ?2",
                params![key, cur.id],
            )?;
            self.release_alias(&key)?;
            self.conn.execute(
                "INSERT INTO project_alias (key, project_id, rev, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![old_key, cur.id, rev, now_ms()],
            )?;
        }
        self.conn.execute(
            "UPDATE project SET key = ?2, gh_owner = ?3, gh_repo = ?4, rev = ?5 WHERE id = ?1",
            params![cur.id, key, new_owner, new_repo, rev],
        )?;
        // O espelho é relido com os caminhos novos.
        self.conn.execute(
            "DELETE FROM gh_etag WHERE substr(key, 1, length(?1)) = ?1",
            [format!("/repos/{previous}/")],
        )?;
        let reapplied = self.reapply_quarantine(&key)?;
        let project = self.project_by_key(&key)?;
        outside(rev).map_err(LedgerError::Conflict)?;
        tx.commit()?;
        Ok(ProjectRenamed {
            project,
            rev,
            previous,
            reapplied,
            docs_note: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IngestResult, Ledger, NewDecision, NewHubProject, NewSession};
    use ct_core::{DecisionOrigin, SessionMode, SessionState, Tool, WorkItemKind};
    use ct_ledger::LocationState;

    fn add(hub: &Hub, owner: &str, repo: &str) -> Result<()> {
        hub.add_project(&NewHubProject {
            owner: owner.into(),
            repo: repo.into(),
            name: repo.into(),
            base_branch: "develop".into(),
            protected_branches: vec![],
        })
        .map(|_| ())
    }

    fn push(hub: &Hub, l: &Ledger) -> IngestResult {
        let batch = l.outbox_pending(10_000).unwrap();
        let r = hub.ingest(l.env_id(), "wsl", &batch).unwrap();
        l.outbox_ack(r.last_seq).unwrap();
        r
    }

    /// Pull da configuração e relato da aplicação, como o ambiente faz.
    fn pull(hub: &Hub, l: &Ledger) -> ct_ledger::ConfigApplied {
        let cfg = hub.env_config(l.env_id(), None, None).unwrap();
        let r = l
            .apply_hub_config(&cfg, |p| format!("/repos/{}", p.repo))
            .unwrap();
        for p in l.pending_applies().unwrap() {
            l.record_apply(p.id, p.config_rev.unwrap(), LocationState::Ok, None)
                .unwrap();
        }
        r
    }

    /// Hub e ambiente com `acme/app` atribuído e aplicado.
    fn cenario() -> (Hub, Ledger) {
        let hub = Hub::open_in_memory().unwrap();
        let l = Ledger::open_in_memory().unwrap();
        add(&hub, "acme", "app").unwrap();
        push(&hub, &l);
        hub.add_assignment("acme", "app", l.env_id(), None).unwrap();
        pull(&hub, &l);
        push(&hub, &l);
        (hub, l)
    }

    fn sessao(l: &Ledger, n: i64) -> String {
        let p = l.list_projects().unwrap()[0].id;
        let wi = l.ensure_work_item(p, n, WorkItemKind::Issue).unwrap();
        let s = l
            .create_session(&NewSession {
                work_item_id: wi.id,
                tool: Tool::Claude,
                cwd: "/wt".into(),
                launch_cmd: vec![],
                model: None,
                mode: SessionMode::Native,
            })
            .unwrap();
        l.transition_session(&s.id, SessionState::Running, None)
            .unwrap();
        l.record_decision(&NewDecision {
            work_item_id: wi.id,
            session_id: Some(s.id.clone()),
            origin: DecisionOrigin::Orientada,
            title: format!("d{n}"),
            context: "c".into(),
            decision: "d".into(),
            consequences: None,
        })
        .unwrap();
        s.id
    }

    fn rename(hub: &Hub, from: (&str, &str), to: (&str, &str)) -> Result<ProjectRenamed> {
        hub.rename_project(from.0, from.1, to.0, to.1, |_| Ok(()))
    }

    fn contar(hub: &Hub, t: &str) -> i64 {
        hub.conn
            .query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn historico_e_outbox_atrasado_seguem_o_projeto() {
        let (hub, l) = cenario();
        let local = l.list_projects().unwrap()[0].id;
        let s = sessao(&l, 1);
        l.transition_session(&s, SessionState::Exited, Some(0))
            .unwrap();
        push(&hub, &l);
        let antes = hub.find_project("acme", "app").unwrap().unwrap();

        // Com o ambiente desligado, ainda com trabalho no outbox.
        let s = sessao(&l, 2);
        l.transition_session(&s, SessionState::Exited, Some(0))
            .unwrap();
        let r = rename(&hub, ("acme", "app"), ("Acme-Org", "acme-web")).unwrap();
        assert_eq!((r.project.id, r.previous.as_str()), (antes.id, "acme/app"));
        assert_eq!(hub.find_project("acme", "app").unwrap(), None);
        assert_eq!(hub.project_assignments(antes.id).unwrap().len(), 1);

        // Metade chega com o nome antigo (antes do pull), metade depois.
        let batch = l.outbox_pending(3).unwrap();
        let a = hub.ingest(l.env_id(), "wsl", &batch).unwrap();
        assert_eq!((a.applied, a.quarantined, a.discarded), (3, 0, 0), "{a:?}");
        l.outbox_ack(a.last_seq).unwrap();
        let applied = pull(&hub, &l);
        assert_eq!(applied.updated, ["acme-org/acme-web"]);
        assert!(applied.added.is_empty() && applied.unassigned.is_empty());
        let p = l.get_project(local).unwrap();
        assert_eq!(
            (&*p.gh_repo, &*p.repo_path, p.unassigned_at),
            ("acme-web", "/repos/app", None)
        );
        let b = push(&hub, &l);
        assert_eq!((b.quarantined, b.discarded), (0, 0), "{b:?}");
        assert_eq!(contar(&hub, "push_quarantine"), 0);
        assert_eq!(hub.list_work_items(antes.id).unwrap().len(), 2);
        assert_eq!((contar(&hub, "session"), contar(&hub, "decision")), (2, 2));
        let a = &hub.project_assignments(antes.id).unwrap()[0];
        assert_eq!(a.applied_rev, Some(r.rev));
    }

    #[test]
    fn recusas_nao_mudam_nada() {
        let (hub, l) = cenario();
        add(&hub, "acme", "outro").unwrap();
        let rev = hub.config_rev().unwrap();
        let err = |to, outside: std::result::Result<(), String>| {
            let e = hub
                .rename_project("acme", "app", "acme", to, |_| outside)
                .unwrap_err()
                .to_string();
            assert_eq!(hub.config_rev().unwrap(), rev);
            assert!(hub.find_project("acme", "app").unwrap().is_some());
            assert_eq!(contar(&hub, "project_alias"), 0);
            e
        };
        assert!(err("outro", Ok(())).contains("já está cadastrado"));
        assert!(err("app", Ok(())).contains("já é"));
        assert!(err("novo", Err("docs ocupados".into())).contains("docs ocupados"));
        sessao(&l, 1);
        push(&hub, &l);
        let e = err("novo", Ok(()));
        assert!(e.contains("sessão viva em wsl (/wt)"), "{e}");
    }

    #[test]
    fn lapide_no_destino_nome_antigo_reusado_e_volta() {
        let (hub, l) = cenario();
        add(&hub, "acme", "web").unwrap();
        hub.delete_project("acme", "web").unwrap();
        rename(&hub, ("acme", "app"), ("acme", "web")).unwrap();

        // O nome antigo só fica livre quando o ambiente relata a troca.
        let e = add(&hub, "acme", "app").unwrap_err().to_string();
        assert!(e.contains("wsl"), "{e}");
        pull(&hub, &l);
        push(&hub, &l);
        // Voltar ao nome antigo: ele deixa de ser apelido.
        let r = rename(&hub, ("acme", "web"), ("acme", "app")).unwrap();
        assert_eq!(hub.project_aliases(r.project.id).unwrap(), ["acme/web"]);
        pull(&hub, &l);
        push(&hub, &l);
        assert_eq!(l.list_projects().unwrap()[0].repo_path, "/repos/app");
        add(&hub, "acme", "web").unwrap();
        assert!(hub.project_aliases(r.project.id).unwrap().is_empty());
    }

    /// O mesmo merge visto com os dois nomes fica um evento só.
    #[test]
    fn evento_do_github_nao_duplica_com_o_nome_antigo() {
        let (hub, l) = cenario();
        let p = l.list_projects().unwrap()[0].id;
        l.ensure_work_item(p, 1, WorkItemKind::Issue).unwrap();
        push(&hub, &l);
        rename(&hub, ("acme", "app"), ("acme", "web")).unwrap();
        let evento = |seq, repo: &str| crate::OutboxEntry {
            seq,
            created_at: 1,
            change: SyncChange::Event(ct_ledger::EventChange {
                uid: format!("gh:pr:acme/{repo}#9:merged"),
                env_id: l.env_id().into(),
                hlc: seq,
                ts: 1,
                owner: "acme".into(),
                repo: repo.into(),
                gh_number: Some(1),
                session_id: None,
                kind: "pr_seen".into(),
                payload: serde_json::json!({}),
            }),
        };
        let antes = contar(&hub, "event");
        for (seq, repo) in [(900, "web"), (901, "app"), (902, "web")] {
            let r = hub.ingest(l.env_id(), "wsl", &[evento(seq, repo)]).unwrap();
            assert_eq!(r.applied, 1);
        }
        assert_eq!(contar(&hub, "event"), antes + 1);
    }
}
