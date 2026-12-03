//! Consulta dirigida aos PRs em revisão da execução de épico (#403, #399):
//! sem ela, o motor só sabe do merge de uma sub-issue na `wip` pelo sync
//! periódico com o GitHub (3 min por padrão). Enquanto há execução ativa, o
//! hub relê pelo número, a cada [`WATCH_INTERVAL`], só os PRs abertos no
//! espelho com base na `wip` de uma execução ativa, com o ETag da leitura
//! anterior (`If-None-Match`: o `304` não gasta a cota). O PR que deixou de
//! estar aberto (mesclado, fechado ou sumido) dispara o sync completo do
//! projeto, que continua sendo a fonte da verdade, e o motor acorda em
//! seguida. Sem execução ativa, nenhuma consulta.
//!
//! Os ETags ficam em memória ([`Etags`]), separados dos do sync: a leitura
//! aqui não grava nada no espelho, então gravar o ETag na chave do sync
//! faria o sync receber `304` de uma mudança que ele ainda não aplicou.

use ct_gh::sync::pull_path;
use ct_gh::{Fetched, GhClient, GhError};
use ct_hub_store::Hub;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

/// Intervalo da consulta dirigida.
pub const WATCH_INTERVAL: Duration = Duration::from_secs(20);

/// ETags das leituras anteriores, pelo caminho da consulta.
pub type Etags = HashMap<String, String>;

/// Um PR a observar.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct WatchTarget {
    pub project_id: i64,
    pub owner: String,
    pub repo: String,
    pub pr: i64,
}

impl WatchTarget {
    pub fn path(&self) -> String {
        pull_path(&self.owner, &self.repo, self.pr)
    }
}

/// Os PRs abertos no espelho com base na `wip` de uma execução ativa, de
/// projetos GitHub, sem repetir.
pub fn targets(h: &Hub) -> ct_ledger::Result<Vec<WatchTarget>> {
    let mut out = BTreeSet::new();
    for run in h.active_epic_runs()? {
        let Some(project) = h.find_project(&run.owner, &run.repo)? else {
            continue;
        };
        if project.tracker.kind() != ct_core::TrackerKind::Github {
            continue;
        }
        let Some(wip) = h
            .find_work_item(&run.owner, &run.repo, run.epic)?
            .and_then(|w| w.branch)
        else {
            continue;
        };
        for pr in h.open_prs(project.id)? {
            if pr.base == wip {
                out.insert(WatchTarget {
                    project_id: project.id,
                    owner: project.gh_owner.clone(),
                    repo: project.gh_repo.clone(),
                    pr: pr.number,
                });
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// Uma rodada: lê cada alvo com o ETag guardado e devolve os projetos com
/// algum PR que deixou de estar aberto. O ETag só é guardado do PR ainda
/// aberto: o que mudou continua vindo inteiro até o sync do projeto o tirar
/// dos alvos (um sync que falhe não perde a mudança). ETags de PRs que
/// saíram dos alvos são descartados. Erro de rede num PR não derruba a
/// rodada: fica no log e o próximo ciclo tenta de novo.
pub fn poll(
    targets: &[WatchTarget],
    client: impl Fn(i64) -> Option<GhClient>,
    etags: &mut Etags,
) -> BTreeSet<i64> {
    let mut changed = BTreeSet::new();
    let mut clients: BTreeMap<i64, Option<GhClient>> = BTreeMap::new();
    for t in targets {
        let Some(api) = clients
            .entry(t.project_id)
            .or_insert_with(|| client(t.project_id))
            .as_ref()
        else {
            continue;
        };
        let path = t.path();
        match api.get_one(&path, etags.get(&path).map(String::as_str)) {
            Ok(Fetched::NotModified) => {}
            Ok(Fetched::Modified { body, etag }) => {
                let open = body.get("merged_at").is_none_or(|m| m.is_null())
                    && body.get("state").and_then(|s| s.as_str()) == Some("open");
                if open {
                    if let Some(e) = etag {
                        etags.insert(path, e);
                    }
                } else {
                    etags.remove(&path);
                    changed.insert(t.project_id);
                }
            }
            // O PR sumiu (ou o token não o vê): o sync fecha no espelho.
            Err(GhError::Http {
                status: 404 | 410, ..
            }) => {
                etags.remove(&path);
                changed.insert(t.project_id);
            }
            Err(e) => {
                tracing::warn!(
                    "execução de épico: consulta ao PR #{} de {}/{} falhou: {e}",
                    t.pr,
                    t.owner,
                    t.repo
                );
            }
        }
    }
    let live: BTreeSet<String> = targets.iter().map(WatchTarget::path).collect();
    etags.retain(|k, _| live.contains(k));
    changed
}

/// Texto do tempo entre o merge e a detecção, para o evento do nó
/// `mesclada` (#399): `" (percebido 12 s depois do merge)"`. Vazio sem a
/// hora do merge ou com o relógio fora de ordem.
pub fn detection_text(merged_at: Option<i64>, now: i64) -> String {
    let Some(at) = merged_at.filter(|at| *at > 0 && *at <= now) else {
        return String::new();
    };
    let secs = (now - at) / 1000;
    if secs < 120 {
        format!(" (percebido {secs} s depois do merge)")
    } else {
        format!(" (percebido {} min depois do merge)", secs / 60)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ct_core::PrState;
    use ct_gh::fake::{fake_gh, FakeGitHub, FAKE_GH_TOKEN_TIMEOUT};
    use ct_gh::GhConfig;
    use ct_hub_store::{NewEpicRun, NewHubProject};
    use ct_ledger::{GithubSnapshot, IssueRow, PrRow};
    use serde_json::json;

    /// Hub com o épico 10 (`wip/10-x`) e os PRs dados no espelho.
    pub(crate) fn hub_with(prs: &[(i64, &str, PrState)]) -> (Hub, i64) {
        let hub = Hub::open_in_memory().unwrap();
        let pid = hub
            .add_project(&NewHubProject {
                owner: "acme".into(),
                repo: "acme-web".into(),
                name: "acme-web".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap()
            .project
            .id;
        hub.conn()
            .execute_batch(&format!(
                "INSERT INTO env (env_id, name, created_at, last_seen_at) VALUES ('env-a', 'a', 1, 1);
                 INSERT INTO work_item (project_id, gh_number, kind, status, branch, created_at)
                   VALUES ({pid}, 10, 'epic', 'em_execucao', 'wip/10-x', 1);
                 INSERT INTO work_item (project_id, gh_number, kind, status, branch, created_at)
                   VALUES ({pid}, 11, 'issue', 'em_execucao', 'feat/11', 1);"
            ))
            .unwrap();
        let wi = hub
            .find_work_item("acme", "acme-web", 11)
            .unwrap()
            .unwrap()
            .id;
        let issue = |n: i64, parent: Option<i64>| IssueRow {
            gh_number: n,
            title: format!("Issue {n}"),
            state: "open".into(),
            parent_number: parent,
            ..Default::default()
        };
        hub.apply_github(
            &GithubSnapshot {
                project_id: pid,
                issues: vec![issue(10, None), issue(11, Some(10))],
                prs: prs
                    .iter()
                    .map(|(n, base, state)| PrRow {
                        number: *n,
                        work_item_id: wi,
                        head: "feat/11".into(),
                        base: base.to_string(),
                        state: *state,
                        url: String::new(),
                        updated_at: 1,
                        head_sha: None,
                    })
                    .collect(),
                ..Default::default()
            },
            "env-a",
        )
        .unwrap();
        (hub, pid)
    }

    pub(crate) fn start_run(hub: &Hub, pid: i64) {
        hub.create_epic_run(
            &NewEpicRun {
                project_id: pid,
                epic: 10,
                env_id: "env-a".into(),
                started_by: "fulano".into(),
                max_parallel: None,
                plan_model: None,
                plan_effort: None,
            },
            1,
        )
        .unwrap();
    }

    #[test]
    fn alvos_so_com_execucao_ativa_e_pr_aberto_na_wip() {
        let (hub, pid) = hub_with(&[
            (21, "wip/10-x", PrState::Open),
            (22, "develop", PrState::Open),
            (23, "wip/10-x", PrState::Merged),
        ]);
        // Sem execução ativa, nada a consultar.
        assert!(targets(&hub).unwrap().is_empty());
        start_run(&hub, pid);
        let t = targets(&hub).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].pr, 21);
        assert_eq!(t[0].path(), "/repos/acme/acme-web/pulls/21");
    }

    fn client(gh: &FakeGitHub, dir: &std::path::Path) -> GhClient {
        let bin = fake_gh(dir, "tok");
        GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(FAKE_GH_TOKEN_TIMEOUT),
        )
    }

    fn pr_json(state: &str, merged: bool) -> serde_json::Value {
        json!({ "number": 21, "state": state,
                "merged_at": if merged { json!("2026-12-01T10:00:00Z") } else { json!(null) },
                "head": { "ref": "feat/11" }, "base": { "ref": "wip/10-x" },
                "html_url": "https://github.com/acme/acme-web/pull/21",
                "updated_at": "2026-12-01T10:00:00Z" })
    }

    /// ETag e `304`: o PR aberto que não mudou não dispara nada; o mesclado
    /// dispara o sync do projeto e continua disparando (sem ETag) até sair
    /// dos alvos; o sumido também dispara.
    #[test]
    fn consulta_com_etag_e_304() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let api = client(&gh, tmp.path());
        let t = vec![WatchTarget {
            project_id: 7,
            owner: "acme".into(),
            repo: "acme-web".into(),
            pr: 21,
        }];
        let path = t[0].path();
        gh.set(&path, pr_json("open", false));
        let mut etags = Etags::new();
        assert!(poll(&t, |_| Some(api.clone()), &mut etags).is_empty());
        assert!(etags.contains_key(&path));
        // Sem mudança: a segunda leitura vai com o ETag e volta em `304`.
        gh.clear_requests();
        assert!(poll(&t, |_| Some(api.clone()), &mut etags).is_empty());
        let reqs = gh.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].1.as_deref(), etags.get(&path).map(String::as_str));
        // Mesclado: dispara o projeto, sem guardar o ETag.
        gh.set(&path, pr_json("closed", true));
        assert_eq!(
            poll(&t, |_| Some(api.clone()), &mut etags),
            BTreeSet::from([7])
        );
        assert!(!etags.contains_key(&path));
        assert_eq!(
            poll(&t, |_| Some(api.clone()), &mut etags),
            BTreeSet::from([7])
        );
        // Sumido (`404`): também.
        gh.fail_next(&path, 404, &[]);
        assert_eq!(
            poll(&t, |_| Some(api.clone()), &mut etags),
            BTreeSet::from([7])
        );
        // Erro de rede ou permissão: só o log; fora dos alvos, o ETag sai.
        gh.set(&path, pr_json("open", false));
        poll(&t, |_| Some(api.clone()), &mut etags);
        assert!(etags.contains_key(&path));
        gh.fail_next(&path, 500, &[]);
        assert!(poll(&t, |_| Some(api.clone()), &mut etags).is_empty());
        poll(&[], |_| Some(api.clone()), &mut etags);
        assert!(etags.is_empty());
    }

    #[test]
    fn texto_do_tempo_de_deteccao() {
        assert_eq!(
            detection_text(Some(1_000), 13_000),
            " (percebido 12 s depois do merge)"
        );
        assert_eq!(
            detection_text(Some(1_000), 1_000 + 216_000),
            " (percebido 3 min depois do merge)"
        );
        assert_eq!(detection_text(None, 13_000), "");
        assert_eq!(detection_text(Some(20_000), 13_000), "");
        assert_eq!(detection_text(Some(0), 13_000), "");
    }
}
