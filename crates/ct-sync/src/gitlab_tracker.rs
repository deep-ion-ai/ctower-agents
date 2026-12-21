//! Rastreador GitLab no ciclo do [`crate::JiraGitlabSync`] (épico #460,
//! issue #463): as issues do projeto pelo glab, no mesmo GitLab da forja e
//! com o mesmo token.
//!
//! O recorte segue o do Jira ([`crate::tracker_sync`]): reconciliação no
//! primeiro ciclo, a cada 24 h e com a configuração mudada, e incremental
//! no resto. A reconciliação lista as issues do filtro do cadastro (labels
//! e milestone), abertas e fechadas, as `max_issues` mais recentes por
//! `updated_at`; o incremental pede `updated_after` (o último sucesso menos
//! a folga), com o mesmo limite. A listagem já traz a issue inteira; o que
//! se lê de cada issue nova ou que mudou é a hierarquia de work items (o
//! pai, pelo GraphQL), 4 por vez, como o `issue view` do Jira. As fixadas
//! (com work item, fora do filtro) e as que o último ciclo não leu são
//! lidas pelo número (`issues/<iid>` e a hierarquia).
//!
//! Épicos e sub-issues (#464): a issue com a `epic_label` é épico, com ou
//! sem filhos; os itens filhos da hierarquia têm o pai no `parent_number`,
//! e a issue com filhos tem sub-issues mesmo sem a label (a regra de pais
//! do GitHub). A hierarquia vale dos dois lados: o pai lido no ciclo corrige
//! o pai dos filhos já espelhados que o ciclo não releu.
//!
//! A marca da reconciliação (`gitlab:full:<owner>/<repo>`) leva o caminho
//! do projeto, o host, a label de épico e o mapa de labels (mudar um deles
//! relê todas as issues) e o filtro (labels, milestone e limite: mudar um
//! deles poda sem reler). Na reconciliação, a própria listagem é o conjunto
//! do filtro: o que saiu dele sai do espelho, menos as issues com work item
//! e os ancestrais delas (`gitlab:pinned:`), com as mesmas travas do Jira
//! (listagem vazia, poda de mais da metade com o filtro igual). A falha de
//! uma issue vai para `gitlab:retry:` e o ciclo termina com aviso; token
//! recusado, glab sumido ou falhas seguidas derrubam o ciclo; a issue que
//! não existe mais (404) só sai da leitura.

use crate::tracker_sync::{
    link_batch, mark_key, prune_plan, read_all, schedule, CycleError, Failure, Fetched, OnBatch,
    Pruned, Tag, TrackerInput, INCREMENTAL_SLACK_MIN,
};
use ct_core::{GitlabTrackerConfig, TrackerKind};
use ct_gitlab::{issue_row, GitlabError, Glab, Hierarchy, IssueQuery};
use ct_jira::Secret;
use ct_ledger::{IssueRow, Project};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::AtomicUsize;

/// Versão do que a leitura extrai de cada issue do GitLab: subir o número
/// relê o projeto uma vez, como o `MIRROR_VERSION` do Jira.
pub const GITLAB_MIRROR_VERSION: i64 = 1;

const TAG: Tag = Tag {
    tracker: "gitlab",
    filter: "filtro",
};

/// Chaves da marca que dizem o conjunto espelhado (o filtro).
const FILTER_KEYS: [&str; 3] = ["labels", "milestone", "max_issues"];

/// Caminho do projeto das issues: o do cadastro do rastreador (o mesmo da
/// forja) ou, vazio, o `owner/repo` do projeto.
pub(crate) fn issues_path(project: &Project, cfg: &GitlabTrackerConfig) -> String {
    match cfg.path.trim().trim_matches('/') {
        "" => format!("{}/{}", project.gh_owner, project.gh_repo),
        p => p.to_string(),
    }
}

/// "Adicionar issue pelo ID" (#466): `12`, `#12`, `grupo/projeto#12` ou o
/// link `…/grupo/projeto/-/issues/12` (ou `/-/work_items/12`) → o número
/// da issue no projeto `path`. A mensagem de erro diz o que está errado
/// (formato ou referência de outro projeto).
pub fn normalize_issue_ref(path: &str, input: &str) -> Result<i64, String> {
    let raw = input.trim();
    let invalid =
        || format!("referência inválida: \"{raw}\" (use {path}#123, #123 ou só o número)");
    let number = |s: &str| -> Result<i64, String> {
        match s.parse::<i64>() {
            Ok(n) if n > 0 && s.bytes().all(|b| b.is_ascii_digit()) => Ok(n),
            _ => Err(invalid()),
        }
    };
    let other = |p: &str| -> Result<(), String> {
        match p.trim_matches('/').eq_ignore_ascii_case(path) {
            true => Ok(()),
            false => Err(format!(
                "{raw} é de outro projeto: as issues deste estão em {path}"
            )),
        }
    };
    // O link: `https://host/<path>/-/issues/<n>`, com query ou âncora.
    let link = raw
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    for sep in ["/-/issues/", "/-/work_items/"] {
        if let Some((before, n)) = link.rsplit_once(sep) {
            let n = number(n)?;
            // Sem o esquema e o host, sobra o caminho do projeto.
            let rest = before.split_once("://").map_or(before, |(_, r)| r);
            let p = rest.split_once('/').map_or("", |(_, p)| p);
            other(p)?;
            return Ok(n);
        }
    }
    if let Some(n) = raw.strip_prefix('#') {
        return number(n);
    }
    match raw.rsplit_once('#') {
        Some((p, n)) if !p.trim().is_empty() => {
            let n = number(n.trim())?;
            other(p.trim())?;
            Ok(n)
        }
        Some(_) => Err(invalid()),
        None => number(raw),
    }
}

/// O que muda o resultado da leitura de cada issue: com outro valor, a
/// reconciliação relê todas as issues listadas.
fn read_fingerprint(cfg: &GitlabTrackerConfig, path: &str, host: &str) -> Value {
    let labels: Vec<Value> = cfg
        .label_map
        .iter()
        .map(|(k, v)| json!([k.trim().to_lowercase(), v]))
        .collect();
    json!({
        "mirror": GITLAB_MIRROR_VERSION,
        "path": path.to_lowercase(),
        "host": host.trim().to_lowercase(),
        "epic_label": cfg.epic_label.trim().to_lowercase(),
        "label_map": labels,
    })
}

/// O filtro do espelho: as labels (sem caixa nem ordem), o milestone e o
/// limite.
fn filter_fingerprint(cfg: &GitlabTrackerConfig) -> [Value; 3] {
    let mut labels: Vec<String> = cfg
        .labels
        .iter()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    labels.sort();
    labels.dedup();
    [
        labels.into(),
        cfg.milestone.trim().into(),
        cfg.issue_limit().into(),
    ]
}

/// Recorte de um ciclo do GitLab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) query: IssueQuery,
    /// Relê todas as issues listadas (a configuração da leitura mudou).
    pub(crate) reread_all: bool,
    /// Nova marca da reconciliação, gravada só com o sucesso do ciclo.
    pub(crate) mark: Option<String>,
    /// Reconciliação: a listagem é o conjunto do filtro, e o que saiu dele
    /// é podado.
    pub(crate) prune: bool,
    /// O filtro mudou desde a última reconciliação (a poda grande é
    /// esperada).
    pub(crate) filter_changed: bool,
}

pub(crate) fn plan(
    cfg: &GitlabTrackerConfig,
    path: &str,
    host: &str,
    input: &TrackerInput,
    now: i64,
) -> Plan {
    let s = schedule(
        read_fingerprint(cfg, path, host),
        &FILTER_KEYS,
        &filter_fingerprint(cfg),
        input,
        now,
    );
    let limit = Some(cfg.issue_limit());
    if s.full {
        return Plan {
            query: IssueQuery::from_config(cfg, None, limit),
            reread_all: s.reread_all,
            mark: s.mark,
            prune: true,
            filter_changed: s.filter_changed,
        };
    }
    // O cursor fica no último sucesso, menos a folga (relógios e issues
    // gravadas durante o ciclo anterior).
    let since = input.last_ok_at.unwrap_or(now) - INCREMENTAL_SLACK_MIN * 60_000;
    Plan {
        query: IssueQuery::from_config(cfg, Some(since.max(0)), limit),
        reread_all: false,
        mark: None,
        prune: false,
        filter_changed: false,
    }
}

/// Uma issue a ler no ciclo: a da listagem (só falta a hierarquia) ou,
/// sem ela, pelo número.
#[derive(Debug, Clone)]
struct Item {
    iid: i64,
    listed: Option<Value>,
}

impl std::fmt::Display for Item {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}", self.iid)
    }
}

/// `iid` da issue da API.
fn iid_of(v: &Value) -> Option<i64> {
    v.get("iid").and_then(Value::as_i64).filter(|n| *n > 0)
}

/// `updated_at` da issue da API (ms).
fn updated_of(v: &Value) -> Option<i64> {
    v.get("updated_at")
        .and_then(Value::as_str)
        .and_then(ct_core::parse_iso8601)
}

/// Números guardados no `gh_etag` (`12 15`; aceita `#12`).
fn numbers(keys: &[String]) -> impl Iterator<Item = i64> + '_ {
    keys.iter()
        .filter_map(|k| k.trim().trim_start_matches('#').parse().ok())
        .filter(|n: &i64| *n > 0)
}

/// O que a falha de leitura de uma issue faz com o ciclo: token recusado,
/// glab sumido e credencial falhando derrubam; o 403 não conta nas
/// seguidas (o GitLab respondeu); o 404 de uma issue lida pelo número
/// (apagada ou movida) só a tira da leitura.
fn failure(e: &GitlabError) -> Failure {
    match e {
        GitlabError::Unauthorized | GitlabError::NotFound(_) | GitlabError::Credential(_) => {
            Failure::Fatal
        }
        GitlabError::Forbidden(_) => Failure::Uncounted,
        GitlabError::Missing(_) => Failure::Gone,
        _ => Failure::Counted,
    }
}

/// A issue (da listagem ou pelo número) e a hierarquia dela. O 404 da
/// hierarquia é falha da issue, não sumiço: só o da issue a tira.
fn read_item(
    cli: &Glab,
    token: &Secret,
    path: &str,
    it: &Item,
) -> Result<(Value, Hierarchy), GitlabError> {
    let v = match &it.listed {
        Some(v) => v.clone(),
        None => cli.issue(token, path, it.iid)?,
    };
    let h = cli.hierarchy(token, path, it.iid).map_err(|e| match e {
        GitlabError::Missing(m) => GitlabError::Failed(m),
        e => e,
    })?;
    Ok((v, h))
}

/// O lado do pai da hierarquia (#464): a issue lida no ciclo diz os filhos
/// dela, e os filhos já no espelho que o ciclo não leu (sem `updated_at`
/// novo, ou fora do incremental) passam a apontar para ela; os que
/// apontavam para ela e não estão mais entre os filhos ficam sem pai. A
/// hierarquia lida do próprio filho prevalece. Filho fora do espelho (fora
/// do filtro) não entra: o conjunto espelhado é o do filtro, como no Jira.
fn adopt_children(
    kids: &BTreeMap<i64, HashSet<i64>>,
    read: &HashSet<i64>,
    input: &TrackerInput,
    applied: &HashMap<i64, IssueRow>,
) -> Vec<IssueRow> {
    let row = |n: i64| applied.get(&n).or_else(|| input.cached.get(&n));
    let mut out: BTreeMap<i64, IssueRow> = BTreeMap::new();
    for (&p, cs) in kids {
        let mut cs: Vec<i64> = cs.iter().copied().collect();
        cs.sort();
        for c in cs {
            if c == p || read.contains(&c) || out.contains_key(&c) {
                continue;
            }
            if let Some(r) = row(c).filter(|r| r.parent_number != Some(p)) {
                let mut r = r.clone();
                r.parent_number = Some(p);
                out.insert(c, r);
            }
        }
    }
    let mirror: BTreeSet<i64> = input.cached.keys().chain(applied.keys()).copied().collect();
    for n in mirror {
        if read.contains(&n) || out.contains_key(&n) {
            continue;
        }
        let Some(r) = row(n) else { continue };
        let orphan = r
            .parent_number
            .and_then(|p| kids.get(&p))
            .is_some_and(|cs| !cs.contains(&n));
        if orphan {
            let mut r = r.clone();
            r.parent_number = None;
            out.insert(n, r);
        }
    }
    out.into_values().collect()
}

/// Busca o projeto no GitLab: lista o recorte do ciclo e lê cada issue nova
/// ou que mudou desde o cache, em lotes de `batch_size` entregues ao
/// `on_batch` (que grava), como o `fetch` do Jira. A marca da
/// reconciliação, as fixadas e as issues a ler de novo só vão no
/// [`Fetched`], gravado no fim do ciclo.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch(
    cli: &Glab,
    token: &Secret,
    cfg: &GitlabTrackerConfig,
    project: &Project,
    input: &TrackerInput,
    now: i64,
    batch_size: usize,
    on_batch: &mut OnBatch<'_>,
) -> Result<Fetched, CycleError> {
    let path = issues_path(project, cfg);
    let plan = plan(cfg, &path, cli.host(), input, now);
    let slug = format!("{}/{}", project.gh_owner, project.gh_repo);
    let listed = cli
        .list_issues(token, &path, &plan.query)
        .map_err(|e| e.to_string())?;
    on_batch(Vec::new(), listed.len(), 0)?;

    // O conjunto do filtro (na reconciliação): o que a listagem trouxe e
    // entra no espelho (sem as de papel `ignore`).
    let mut inside = HashSet::new();
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for v in listed {
        let Some(iid) = iid_of(&v) else { continue };
        if !seen.insert(iid) {
            continue;
        }
        if issue_row(&v, &Hierarchy::default(), cfg).is_some() {
            inside.insert(iid);
        }
        let updated = updated_of(&v);
        let changed = plan.reread_all
            || updated.is_none()
            || input.cached.get(&iid).map(|c| c.updated_at) != updated;
        if changed {
            items.push(Item {
                iid,
                listed: Some(v),
            });
        }
    }
    // No incremental, as que o último ciclo não leu (o `updated_after` não
    // as traria de novo); na reconciliação, a listagem já traz as que
    // existem. As fixadas, a listagem nunca traz: lidas em todo ciclo.
    let retry = if plan.mark.is_none() {
        input.retry.as_slice()
    } else {
        &[]
    };
    for iid in numbers(retry).chain(numbers(&input.pinned)) {
        if seen.insert(iid) {
            items.push(Item { iid, listed: None });
        }
    }

    let total = items.len();
    if total > 0 {
        on_batch(Vec::new(), 0, total)?;
    }
    let in_a_row = AtomicUsize::new(0);
    let mut failed = Vec::new();
    let mut failed_iids = Vec::new();
    let mut done = 0;
    let mut applied: HashMap<i64, IssueRow> = HashMap::new();
    let mut parents = HashSet::new();
    // Os lidos neste ciclo (com a hierarquia) e os filhos de cada um.
    let mut read_iids = HashSet::new();
    let mut kids: BTreeMap<i64, HashSet<i64>> = BTreeMap::new();
    for chunk in items.chunks(batch_size.max(1)) {
        let read = read_all(
            chunk,
            &in_a_row,
            |it| read_item(cli, token, &path, it),
            failure,
        );
        // As que sumiram (404) não estão em `ok` nem em `failed`.
        done += chunk.len();
        for (it, e) in read.failed {
            tracing::warn!("gitlab: {slug} {it} não lida: {e}");
            failed_iids.push(it.iid);
            failed.push((it.to_string(), e.to_string()));
        }
        let rows: Vec<IssueRow> = read
            .ok
            .iter()
            .filter_map(|(v, h)| {
                let r = issue_row(v, h, cfg)?;
                read_iids.insert(r.gh_number);
                kids.insert(r.gh_number, h.children.iter().copied().collect());
                Some(r)
            })
            .collect();
        let rows = link_batch(rows, input, &mut applied, &mut parents);
        // O que o lote leu fica gravado mesmo se o ciclo cair agora.
        on_batch(rows, done, total)?;
        if let Some(e) = read.fatal {
            return Err(e);
        }
    }
    let adopted = adopt_children(&kids, &read_iids, input, &applied);
    if !adopted.is_empty() {
        let rows = link_batch(adopted, input, &mut applied, &mut parents);
        on_batch(rows, done, total)?;
    }

    // Poda: só na reconciliação, com algo já espelhado antes do ciclo (no
    // primeiro, tudo o que foi lido veio do próprio filtro).
    let pruned: Option<Pruned> = if plan.prune && !input.cached.is_empty() {
        prune_plan(TAG, &slug, &inside, input, &applied, plan.filter_changed)
    } else {
        None
    };

    let key = |what: &str| {
        mark_key(
            TrackerKind::Gitlab,
            what,
            &project.gh_owner,
            &project.gh_repo,
        )
    };
    let join = |ns: &[i64]| ns.iter().map(i64::to_string).collect::<Vec<_>>().join(" ");
    let mut etags: Vec<(String, String)> =
        plan.mark.map(|m| (key("full"), m)).into_iter().collect();
    if let Some(p) = &pruned {
        etags.push((key("pinned"), join(&p.kept)));
    }
    if !failed_iids.is_empty() || !input.retry.is_empty() {
        failed_iids.sort();
        etags.push((key("retry"), join(&failed_iids)));
    }
    Ok(Fetched {
        etags,
        failed,
        total,
        pruned,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker_sync::FULL_EVERY_MS;
    use crate::{JiraGitlabSync, TrackerSyncConfig};
    use ct_core::provider::{Connection, CredentialSource, ProviderKind};
    use ct_core::{
        now_ms, ForgeConfig, GitlabConfig, GitlabLabelRole, TrackerConfig, WorkItemKind,
    };
    use ct_gitlab::fake::{api_issue, api_mr, FakeGlab};
    use ct_ledger::{GithubSnapshot, SyncChange};
    use ct_sessions::test_support::{FakeClaude, TestEnv};

    const HOST: &str = "git.exemplo.test";
    const PATH: &str = "deep-ion-ai/demo";
    const TOKEN: &str = "token-de-teste";
    const CONN: i64 = 8;

    struct Gl {
        env: TestEnv,
        glab: FakeGlab,
        sync: JiraGitlabSync,
    }

    fn tracker(edit: impl FnOnce(&mut GitlabTrackerConfig)) -> GitlabTrackerConfig {
        let mut t = GitlabTrackerConfig {
            path: PATH.into(),
            label_map: [("bug".to_string(), GitlabLabelRole::Bug)].into(),
            connection: Some(CONN),
            ..GitlabTrackerConfig::default()
        };
        edit(&mut t);
        t
    }

    /// O projeto do `TestEnv` vira GitLab + GitLab pelo pull do hub, com a
    /// mesma conexão nos dois lados; `sync` = este é o ambiente de sync.
    fn assign(env: &TestEnv, t: GitlabTrackerConfig, sync: bool, rev: i64) {
        env.assign_provider(
            TrackerConfig::Gitlab(t),
            ForgeConfig::Gitlab(GitlabConfig {
                path: PATH.into(),
                clone_url: format!("https://{HOST}/{PATH}.git"),
                connection: Some(CONN),
            }),
            sync,
            rev,
        );
        env.cfg.credentials.set_connections(
            vec![Connection {
                id: CONN,
                name: "gitlab-acme".into(),
                kind: ProviderKind::Gitlab,
                endpoint: HOST.into(),
                credential: CredentialSource::Command {
                    cmd: format!("printf '{TOKEN}\\n'"),
                },
                options: json!({}),
                created_at: 0,
                updated_at: 0,
            }],
            Default::default(),
        );
    }

    fn setup_with(sync: bool, edit: impl FnOnce(&mut GitlabTrackerConfig)) -> Gl {
        let env = TestEnv::new(FakeClaude::exit(0));
        let glab = FakeGlab::new(env.tmp.path(), HOST, TOKEN);
        assign(&env, tracker(edit), sync, 1);
        let cfg =
            TrackerSyncConfig::new("jira-ausente").with_glab_bin(glab.bin().to_str().unwrap());
        let sync = JiraGitlabSync::new(env.sessions.sync_handle(), cfg);
        Gl { env, glab, sync }
    }

    fn setup(sync: bool) -> Gl {
        setup_with(sync, |_| {})
    }

    /// Issue aberta da API, com o `updated_at` em `minute` (para mudar).
    fn issue(iid: i64, minute: u32, labels: &[&str]) -> Value {
        let mut v = api_issue(HOST, PATH, iid, "opened", labels);
        v["updated_at"] = format!("2026-10-28T13:{minute:02}:00.000Z").into();
        v
    }

    impl Gl {
        fn issues(&self) -> Vec<IssueRow> {
            let mut v = self
                .env
                .sessions
                .ledger()
                .list_issues(self.env.project_id)
                .unwrap();
            v.sort_by_key(|i| i.gh_number);
            v
        }

        fn numbers(&self) -> Vec<i64> {
            self.issues().iter().map(|i| i.gh_number).collect()
        }

        fn etag(&self, what: &str) -> Option<String> {
            let key = mark_key(TrackerKind::Gitlab, what, "deep-ion-ai", "demo");
            self.env.sessions.ledger().etag(&key).unwrap()
        }

        fn error(&self) -> String {
            self.env.sessions.ledger().sync_states().unwrap()[0]
                .last_error
                .clone()
                .unwrap_or_default()
        }

        /// As chamadas do glab de um tipo (`issues?`, `issues/<n>`, `graphql`).
        fn calls(&self, what: &str) -> Vec<String> {
            self.glab
                .calls()
                .into_iter()
                .filter(|c| c.contains(what))
                .collect()
        }

        /// Issues cuja hierarquia o ciclo leu (`workItems(iid: "<n>")`).
        fn hierarchy_reads(&self) -> Vec<i64> {
            let mut v: Vec<i64> = self
                .calls("\tgraphql\t")
                .iter()
                .filter_map(|c| {
                    let x = c.split("workItems(iid: \"").nth(1)?;
                    x.split('"').next()?.parse().ok()
                })
                .collect();
            v.sort();
            v
        }

        /// A marca da reconciliação passa a ter 24 h: o próximo ciclo é uma
        /// reconciliação com a mesma configuração.
        fn age_mark(&self) {
            let key = mark_key(TrackerKind::Gitlab, "full", "deep-ion-ai", "demo");
            let l = self.env.sessions.ledger();
            let mark = l.etag(&key).unwrap().unwrap();
            let (_, fp) = mark.split_once(' ').unwrap();
            l.apply_github(&GithubSnapshot {
                project_id: self.env.project_id,
                etags: vec![(key.clone(), format!("{} {fp}", now_ms() - FULL_EVERY_MS))],
                synced_at: now_ms(),
                ..GithubSnapshot::default()
            })
            .unwrap();
        }

        fn work_item(&self, number: i64) -> i64 {
            let l = self.env.sessions.ledger();
            l.ensure_work_item(self.env.project_id, number, WorkItemKind::Issue)
                .unwrap()
                .id
        }

        fn outbox(&self) -> Vec<SyncChange> {
            self.env
                .sessions
                .ledger()
                .outbox_pending(1000)
                .unwrap()
                .into_iter()
                .map(|e| e.change)
                .collect()
        }
    }

    /// Critério de aceite da #463: o projeto GitLab + GitLab espelha as
    /// issues no ambiente (com o pai da hierarquia) e, no ambiente de sync,
    /// no hub (`issue_mirror` e `tracker_status`), com o token só no
    /// ambiente do glab.
    #[test]
    fn issues_do_gitlab_entram_no_espelho_e_sobem_ao_hub() {
        let g = setup(true);
        g.glab.set_issues(&[
            issue(1, 1, &["epic"]),
            issue(2, 2, &["bug"]),
            issue(3, 3, &["interna"]),
        ]);
        g.glab.set_hierarchy(HOST, PATH, 2, Some(1), &[]);
        g.glab.set_hierarchy(HOST, PATH, 1, None, &[2]);
        let r = g.sync.sync_all().unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].ok, "{r:?}");
        assert_eq!(r[0].issues, 3);

        let issues = g.issues();
        assert_eq!(issues.len(), 3);
        assert!(issues[0].has_sub_issues, "o épico pela label");
        assert_eq!(issues[1].parent_number, Some(1));
        assert!(issues[1].labels.contains(&"bug".to_string()));
        assert_eq!(issues[1].url, format!("https://{HOST}/{PATH}/-/issues/2"));

        let out = g.outbox();
        let mirrored: Vec<i64> = out
            .iter()
            .filter_map(|c| match c {
                SyncChange::IssueMirror(m) if !m.removed => Some(m.issue.gh_number),
                _ => None,
            })
            .collect();
        assert_eq!(mirrored.len(), 3, "{mirrored:?}");
        let status = out
            .iter()
            .rev()
            .find_map(|c| match c {
                SyncChange::TrackerStatus(t) => Some(t.clone()),
                _ => None,
            })
            .expect("tracker_status no outbox");
        let gl = &status.readiness.gitlab;
        assert_eq!(gl.cli.as_deref(), Some("1.124.0"));
        assert!(gl.credential_ok && gl.api_ok, "{gl:?}");
        assert_eq!(gl.api_scope, Some(true));
        assert!(
            status.readiness.jira.cli.is_none(),
            "sem jira-cli no GitLab"
        );

        // A reconciliação: o filtro e o limite na query, sem updated_after.
        let list = g.calls("/issues?");
        assert_eq!(list.len(), 1, "{list:?}");
        assert!(list[0].contains("per_page=100") && list[0].contains("sort=desc"));
        assert!(!list[0].contains("updated_after"), "{}", list[0]);
        // O token só no ambiente das chamadas à API (o `glab version` vai
        // sem ele), nunca no argv.
        let api = g.calls("\tapi\t");
        assert!(
            api.len() >= 4 && api.iter().all(|c| c.contains("token=ok")),
            "{api:?}"
        );
        assert!(g.glab.calls().iter().all(|c| !c.contains(TOKEN)));
        assert!(g.etag("full").is_some());
    }

    /// O ciclo seguinte é incremental (`updated_after`) e só relê a
    /// hierarquia da issue que mudou.
    #[test]
    fn incremental_por_updated_after_rele_so_o_que_mudou() {
        let g = setup(false);
        g.glab.set_issues(&[issue(1, 1, &[]), issue(2, 2, &[])]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.hierarchy_reads(), vec![1, 2]);

        g.glab.clear_calls();
        g.glab.set_issues(&[issue(1, 1, &[]), issue(2, 9, &[])]);
        let r = g.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        let list = g.calls("/issues?");
        assert!(list[0].contains("updated_after=2"), "{}", list[0]);
        assert_eq!(g.hierarchy_reads(), vec![2], "só a que mudou");
        assert_eq!(
            g.issues()[1].updated_at,
            ct_core::parse_iso8601("2026-10-28T13:09:00.000Z").unwrap()
        );
    }

    /// O filtro do cadastro vai na listagem.
    #[test]
    fn filtro_de_labels_e_milestone_vai_na_listagem() {
        let g = setup_with(false, |t| {
            t.labels = vec!["time-a".into()];
            t.milestone = "Marco 1".into();
            t.max_issues = 5;
        });
        g.glab.set_issues(&[issue(1, 1, &["time-a"])]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        let list = &g.calls("/issues?")[0];
        assert!(list.contains("labels=time-a"), "{list}");
        assert!(list.contains("milestone=Marco%201"), "{list}");
        assert!(list.contains("per_page=100"), "{list}");
    }

    /// Critério de aceite da #463: a falha de uma issue não derruba o
    /// ciclo; ela vai para o retry, fora do recorte do incremental, e é lida
    /// pelo número no ciclo seguinte.
    #[test]
    fn falha_de_uma_issue_vai_para_o_retry_e_e_lida_de_novo() {
        let g = setup(false);
        g.glab
            .set_issues(&[issue(1, 1, &[]), issue(2, 2, &[]), issue(3, 3, &[])]);
        g.glab.set_issue(&issue(2, 2, &[]));
        g.glab.fail_hierarchy(2, true);
        let r = g.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        assert_eq!(g.numbers(), vec![1, 3]);
        assert!(g.error().contains("#2"), "{}", g.error());
        assert_eq!(g.etag("retry").as_deref(), Some("2"));

        // O incremental não traz a 2 (não mudou): ela vem pelo número.
        g.glab.fail_hierarchy(2, false);
        g.glab.set_issues(&[]);
        g.glab.clear_calls();
        let r = g.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        assert_eq!(g.numbers(), vec![1, 2, 3]);
        assert_eq!(g.calls("/issues/2\t").len(), 1, "{:?}", g.glab.calls());
        assert_eq!(g.etag("retry").as_deref(), Some(""));
        assert_eq!(g.error(), "");
    }

    /// Token recusado no meio da leitura derruba o ciclo; o cursor não
    /// avança.
    #[test]
    fn token_recusado_derruba_o_ciclo() {
        let g = setup(false);
        g.glab.set_issues(&[issue(1, 1, &[])]);
        g.glab.fail_401(true);
        let r = g.sync.sync_all().unwrap();
        assert!(!r[0].ok);
        assert!(r[0].error.as_deref().unwrap().contains("401"), "{r:?}");
        assert!(g.issues().is_empty());
        assert!(g.etag("full").is_none());
    }

    /// Falhas seguidas (GitLab fora do ar) derrubam o ciclo, com o que já
    /// foi gravado mantido.
    #[test]
    fn falhas_seguidas_derrubam_o_ciclo() {
        let g = setup(false);
        let issues: Vec<Value> = (1..=12).map(|n| issue(n, 1, &[])).collect();
        g.glab.set_issues(&issues);
        for n in 1..=12 {
            g.glab.fail_hierarchy(n, true);
        }
        let r = g.sync.sync_all().unwrap();
        assert!(!r[0].ok);
        assert!(r[0].error.as_deref().unwrap().contains("seguidas"), "{r:?}");
    }

    /// Critério de aceite da #463: na reconciliação, o que saiu do filtro
    /// sai do espelho (e do hub), menos a issue com work item e o pai dela,
    /// que ficam fixados e são lidos pelo número nos ciclos seguintes.
    #[test]
    fn poda_pelo_filtro_mantem_work_item_e_ancestral() {
        let g = setup(true);
        let all: Vec<Value> = (1..=7).map(|n| issue(n, n as u32, &[])).collect();
        g.glab.set_issues(&all);
        g.glab.set_hierarchy(HOST, PATH, 5, Some(4), &[]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.numbers(), (1..=7).collect::<Vec<_>>());
        g.work_item(5);
        for v in &all {
            g.glab.set_issue(v);
        }

        // Reconciliação com o mesmo filtro: 4, 5 e 7 saíram.
        g.age_mark();
        g.glab.set_issues(&[
            all[0].clone(),
            all[1].clone(),
            all[2].clone(),
            all[5].clone(),
        ]);
        g.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        let r = g.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        assert_eq!(g.numbers(), vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(g.etag("pinned").as_deref(), Some("4 5"));
        let removed: Vec<i64> = g
            .outbox()
            .iter()
            .filter_map(|c| match c {
                SyncChange::IssueMirror(m) if m.removed => Some(m.issue.gh_number),
                _ => None,
            })
            .collect();
        assert_eq!(removed, vec![7]);

        // Incremental: as fixadas vêm pelo número.
        g.glab.clear_calls();
        g.glab.set_issues(&[]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.calls("/issues/4\t").len(), 1, "{:?}", g.glab.calls());
        assert_eq!(g.calls("/issues/5\t").len(), 1);
        assert_eq!(g.numbers(), vec![1, 2, 3, 4, 5, 6]);
    }

    /// Com o filtro igual, a listagem vazia ou a poda de mais da metade do
    /// espelho não podam (provável listagem incompleta).
    #[test]
    fn listagem_vazia_ou_poda_grande_nao_podam() {
        let g = setup(false);
        let all: Vec<Value> = (1..=4).map(|n| issue(n, n as u32, &[])).collect();
        g.glab.set_issues(&all);
        assert!(g.sync.sync_all().unwrap()[0].ok);

        g.age_mark();
        g.glab.set_issues(&[]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.numbers(), vec![1, 2, 3, 4]);

        g.age_mark();
        g.glab.set_issues(&all[..1]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.numbers(), vec![1, 2, 3, 4]);
    }

    /// Mudar o filtro do cadastro é reconciliação com a poda grande
    /// esperada, sem reler a hierarquia do que não mudou.
    #[test]
    fn mudar_o_filtro_poda_sem_reler_tudo() {
        let g = setup(false);
        let all: Vec<Value> = (1..=4).map(|n| issue(n, n as u32, &[])).collect();
        g.glab.set_issues(&all);
        assert!(g.sync.sync_all().unwrap()[0].ok);

        assign(
            &g.env,
            tracker(|t| t.labels = vec!["time-a".into()]),
            false,
            2,
        );
        g.glab.set_issues(&all[..1]);
        g.glab.clear_calls();
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.numbers(), vec![1]);
        assert!(g.hierarchy_reads().is_empty(), "{:?}", g.hierarchy_reads());
    }

    /// Mudar o mapa de labels muda o que se lê de cada issue: relê todas.
    #[test]
    fn mudar_o_mapa_de_labels_rele_tudo() {
        let g = setup(false);
        g.glab
            .set_issues(&[issue(1, 1, &["manutenção"]), issue(2, 2, &[])]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert!(!g.issues()[0].labels.contains(&"chore".to_string()));

        assign(
            &g.env,
            tracker(|t| {
                t.label_map
                    .insert("manutenção".into(), GitlabLabelRole::Chore);
            }),
            false,
            2,
        );
        g.glab.clear_calls();
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.hierarchy_reads(), vec![1, 2]);
        assert!(g.issues()[0].labels.contains(&"chore".to_string()));
    }

    /// Critério de aceite da #464: a issue com a label de épico é o épico,
    /// os itens filhos dela são as sub-issues, e o filho de uma issue que
    /// não é épico segue a regra de pais (a issue com filhos também tem
    /// sub-issues), como no GitHub. Tudo sobe ao hub.
    #[test]
    fn epico_com_filhos_e_neto() {
        let g = setup(true);
        g.glab.set_issues(&[
            issue(1, 1, &["Epic"]),
            issue(2, 2, &[]),
            issue(3, 3, &["bug"]),
            issue(4, 4, &[]),
        ]);
        g.glab.set_hierarchy(HOST, PATH, 1, None, &[2, 3]);
        g.glab.set_hierarchy(HOST, PATH, 2, Some(1), &[4]);
        g.glab.set_hierarchy(HOST, PATH, 3, Some(1), &[]);
        g.glab.set_hierarchy(HOST, PATH, 4, Some(2), &[]);
        assert!(g.sync.sync_all().unwrap()[0].ok);

        let i = g.issues();
        let rel: Vec<_> = i
            .iter()
            .map(|r| (r.gh_number, r.parent_number, r.has_sub_issues))
            .collect();
        assert_eq!(
            rel,
            vec![
                (1, None, true),
                (2, Some(1), true),
                (3, Some(1), false),
                (4, Some(2), false),
            ]
        );
        let up: Vec<(i64, Option<i64>, bool)> = g
            .outbox()
            .iter()
            .filter_map(|c| match c {
                SyncChange::IssueMirror(m) if !m.removed => Some((
                    m.issue.gh_number,
                    m.issue.parent_number,
                    m.issue.has_sub_issues,
                )),
                _ => None,
            })
            .collect();
        for r in &rel {
            assert!(up.contains(r), "{r:?} fora do outbox: {up:?}");
        }
    }

    /// Épico sem filhos é épico (pela label).
    #[test]
    fn epico_vazio_e_epico() {
        let g = setup(false);
        g.glab
            .set_issues(&[issue(1, 1, &["epic"]), issue(2, 2, &[])]);
        g.glab.set_hierarchy(HOST, PATH, 1, None, &[]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        let i = g.issues();
        assert!(i[0].has_sub_issues && i[0].parent_number.is_none());
        assert!(!i[1].has_sub_issues && i[1].parent_number.is_none());
    }

    /// A label de épico removida da issue: sem filhos, ela deixa de ser
    /// épico no próximo ciclo; com filhos, segue com sub-issues (a
    /// hierarquia), como no GitHub.
    #[test]
    fn label_de_epico_removida() {
        let g = setup(false);
        g.glab.set_issues(&[
            issue(1, 1, &["epic"]),
            issue(2, 2, &["epic"]),
            issue(3, 3, &[]),
        ]);
        g.glab.set_hierarchy(HOST, PATH, 2, None, &[3]);
        g.glab.set_hierarchy(HOST, PATH, 3, Some(2), &[]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert!(g.issues()[0].has_sub_issues && g.issues()[1].has_sub_issues);

        g.glab
            .set_issues(&[issue(1, 7, &[]), issue(2, 8, &[]), issue(3, 3, &[])]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        let i = g.issues();
        assert!(!i[0].has_sub_issues, "sem label nem filhos: {:?}", i[0]);
        assert!(i[1].has_sub_issues, "com filhos: {:?}", i[1]);
        assert_eq!(i[2].parent_number, Some(2));
    }

    /// Mudar a label de épico do cadastro relê todas as issues (como o
    /// `type_map` no Jira): o épico passa a ser o da nova label.
    #[test]
    fn mudar_a_label_de_epico_rele_tudo() {
        let g = setup(false);
        g.glab
            .set_issues(&[issue(1, 1, &["epic"]), issue(2, 2, &["Épico"])]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert!(g.issues()[0].has_sub_issues && !g.issues()[1].has_sub_issues);

        assign(&g.env, tracker(|t| t.epic_label = "épico".into()), false, 2);
        g.glab.clear_calls();
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.hierarchy_reads(), vec![1, 2]);
        assert!(!g.issues()[0].has_sub_issues && g.issues()[1].has_sub_issues);
    }

    /// A hierarquia mudada só do lado do pai (o filho sem `updated_at`
    /// novo, fora do incremental): o filho ganha o pai e, retirado dos
    /// filhos, o perde.
    #[test]
    fn hierarquia_mudada_pelo_pai_corrige_o_filho() {
        let g = setup(false);
        g.glab
            .set_issues(&[issue(1, 1, &["epic"]), issue(2, 2, &[])]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.issues()[1].parent_number, None);

        g.glab.set_hierarchy(HOST, PATH, 1, None, &[2]);
        g.glab
            .set_issues(&[issue(1, 5, &["epic"]), issue(2, 2, &[])]);
        g.glab.clear_calls();
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.hierarchy_reads(), vec![1], "o filho não é relido");
        assert_eq!(g.issues()[1].parent_number, Some(1));

        g.glab.set_hierarchy(HOST, PATH, 1, None, &[]);
        g.glab
            .set_issues(&[issue(1, 6, &["epic"]), issue(2, 2, &[])]);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.issues()[1].parent_number, None);
        assert!(g.issues()[0].has_sub_issues, "épico vazio pela label");
    }

    /// Critério de aceite da #463: o token sem o escopo `api` deixa o
    /// projeto não pronto, com o que falta; o GitLab que não diz os escopos
    /// não impede.
    #[test]
    fn prontidao_pede_o_escopo_api() {
        let g = setup(false);
        g.glab.set_issues(&[issue(1, 1, &[])]);
        g.glab.set_scopes(Some(&["read_api", "read_repository"]));
        let r = g.sync.sync_all().unwrap();
        assert!(!r[0].ok);
        let e = r[0].error.clone().unwrap();
        assert!(e.contains("escopo api") && e.contains("read_api"), "{e}");
        let ready = &g.sync.readiness()[0].gitlab;
        assert_eq!(ready.api_scope, Some(false));
        assert!(ready.api_ok);
        assert!(g.calls("/issues?").is_empty(), "sem leitura sem prontidão");

        g.glab.set_scopes(None);
        assert!(g.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.sync.readiness()[0].gitlab.api_scope, None);
        assert_eq!(g.numbers(), vec![1]);
    }

    /// glab ausente: o projeto não fica pronto e diz o binário.
    #[test]
    fn glab_ausente_gera_erro_claro() {
        let env = TestEnv::new(FakeClaude::exit(0));
        assign(&env, tracker(|_| {}), false, 1);
        let sync = JiraGitlabSync::new(
            env.sessions.sync_handle(),
            TrackerSyncConfig::new("jira").with_glab_bin("/nao/existe/glab"),
        );
        let r = sync.sync_all().unwrap();
        assert!(!r[0].ok);
        assert!(
            r[0].error
                .as_deref()
                .unwrap()
                .contains("glab não encontrado"),
            "{r:?}"
        );
        assert!(sync.readiness()[0].gitlab.cli.is_none());
    }

    /// A forja continua no mesmo ciclo: o MR da branch do work item entra
    /// no espelho, com o mesmo token.
    #[test]
    fn mrs_da_forja_no_mesmo_ciclo() {
        let g = setup(false);
        g.glab.set_issues(&[issue(4, 4, &[])]);
        let wi = g.work_item(4);
        let l = g.env.sessions.ledger();
        l.set_work_item_branch(wi, "feat/4-x", "").unwrap();
        l.set_work_item_status(wi, ct_core::WorkItemStatus::EmExecucao, "teste")
            .unwrap();
        drop(l);
        g.glab.set_mrs(
            "feat/4-x",
            &[api_mr(HOST, PATH, 7, "feat/4-x", "opened", "abc")],
        );
        let r = g.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        assert_eq!(r[0].prs, 1);
        assert_eq!(
            g.env.sessions.ledger().prs_for_work_item(wi).unwrap()[0].number,
            7
        );
    }

    /// A issue fora do espelho, para a sessão (#143), e o "Ver issue"
    /// (#434) leem o GitLab na hora.
    #[test]
    fn issue_fora_do_espelho_e_descricao_vem_do_gitlab() {
        let g = setup(false);
        let mut v = issue(9, 9, &[]);
        v["description"] = "Texto em **Markdown**.\r\n".into();
        g.glab.set_issue(&v);
        g.glab.set_hierarchy(HOST, PATH, 9, Some(3), &[]);
        let row = g.sync.fetch_issue(g.env.project_id, 9).unwrap().unwrap();
        assert_eq!(row.parent_number, Some(3));
        assert_eq!(g.numbers(), vec![9]);

        let d = g.sync.issue_description(g.env.project_id, 9).unwrap();
        assert_eq!(d["title"], "Issue 9");
        assert_eq!(d["description"], "Texto em **Markdown**.");
        assert_eq!(d["url"], format!("https://{HOST}/{PATH}/-/issues/9"));

        let e = g.sync.issue_description(g.env.project_id, 99).unwrap_err();
        assert!(e.to_string().contains("GitLab"), "{e}");
    }

    #[test]
    fn normaliza_a_referencia_pelo_caminho() {
        let ok = |s: &str| normalize_issue_ref(PATH, s);
        for s in [
            "12",
            " #12 ",
            "deep-ion-ai/demo#12",
            "Deep-Ion-AI/Demo#12",
            "https://git.exemplo.test/deep-ion-ai/demo/-/issues/12",
            "https://git.exemplo.test/deep-ion-ai/demo/-/issues/12/",
            "https://git.exemplo.test/deep-ion-ai/demo/-/issues/12#note_3",
            "https://git.exemplo.test/deep-ion-ai/demo/-/work_items/12?x=1",
        ] {
            assert_eq!(ok(s), Ok(12), "{s}");
        }
        for s in ["", "#", "abc", "#-1", "0", "demo#", "#12a", "1 2"] {
            let e = ok(s).unwrap_err();
            assert!(e.contains("referência inválida"), "{s}: {e}");
        }
        for s in [
            "outro/projeto#12",
            "https://git.exemplo.test/outro/projeto/-/issues/12",
        ] {
            let e = ok(s).unwrap_err();
            assert!(e.contains("é de outro projeto"), "{s}: {e}");
            assert!(e.contains(PATH), "{e}");
        }
    }

    /// Critério de aceite da #466: a issue fora do filtro entra pelo ID no
    /// espelho, com os pais da hierarquia, e sobe ao hub (`issue_mirror`);
    /// pedida de novo, o GitLab não é chamado.
    #[test]
    fn issue_pelo_id_entra_com_os_pais_e_sobe_ao_hub() {
        let g = setup(true);
        g.glab.set_issue(&issue(1, 1, &["epic"]));
        g.glab.set_issue(&issue(3, 3, &[]));
        g.glab.set_issue(&issue(5, 5, &["bug"]));
        g.glab.set_hierarchy(HOST, PATH, 5, Some(3), &[]);
        g.glab.set_hierarchy(HOST, PATH, 3, Some(1), &[5]);
        g.glab.set_hierarchy(HOST, PATH, 1, None, &[3]);

        let r = g
            .sync
            .add_issue(g.env.project_id, "deep-ion-ai/demo#5")
            .unwrap();
        assert_eq!(r.key, "deep-ion-ai/demo#5");
        assert_eq!((r.number, r.already, r.work_item), (5, false, false));
        assert_eq!(r.title, "Issue 5");
        assert_eq!(r.ancestors, vec![3, 1]);
        assert_eq!(r.warning, None);
        assert_eq!(g.numbers(), vec![1, 3, 5]);
        let issues = g.issues();
        assert!(issues[0].has_sub_issues, "o épico pela label");
        assert_eq!(issues[1].parent_number, Some(1));
        assert_eq!(issues[2].parent_number, Some(3));
        let mut mirrored: Vec<i64> = g
            .outbox()
            .iter()
            .filter_map(|c| match c {
                SyncChange::IssueMirror(m) if !m.removed => Some(m.issue.gh_number),
                _ => None,
            })
            .collect();
        mirrored.sort();
        assert_eq!(mirrored, vec![1, 3, 5]);
        assert!(g.glab.calls().iter().all(|c| !c.contains(TOKEN)));

        // Já no espelho: responde sem o glab, com o work item.
        g.work_item(5);
        g.glab.clear_calls();
        let r = g.sync.add_issue(g.env.project_id, "#5").unwrap();
        assert!(r.already && r.work_item, "{r:?}");
        assert!(g.calls("\tapi\t").is_empty());

        // O pai já espelhado interrompe a subida.
        g.glab.set_issue(&issue(7, 7, &[]));
        g.glab.set_hierarchy(HOST, PATH, 7, Some(3), &[]);
        let r = g
            .sync
            .add_issue(
                g.env.project_id,
                &format!("https://{HOST}/{PATH}/-/issues/7"),
            )
            .unwrap();
        assert!(r.ancestors.is_empty(), "{r:?}");
        assert_eq!(g.numbers(), vec![1, 3, 5, 7]);
    }

    #[test]
    fn erros_da_adicao_pelo_id_no_gitlab() {
        let g = setup_with(false, |t| {
            t.label_map
                .insert("interna".into(), GitlabLabelRole::Ignore);
        });
        let id = g.env.project_id;
        let err = |k: &str| g.sync.add_issue(id, k).unwrap_err().to_string();

        assert!(err("ACME-1").contains("referência inválida"));
        assert!(err("outro/projeto#1").contains("é de outro projeto"));
        let e = err("99");
        assert!(
            e.contains("deep-ion-ai/demo#99 não existe no GitLab"),
            "{e}"
        );

        g.glab.set_issue(&issue(4, 4, &["interna"]));
        let e = err("4");
        assert!(
            e.contains("label \"interna\"") && e.contains("ignora"),
            "{e}"
        );

        g.glab.set_issue(&issue(6, 6, &[]));
        g.glab.fail_issue(6, true);
        let e = err("6");
        assert!(e.starts_with("GitLab, deep-ion-ai/demo#6:"), "{e}");
        assert!(g.numbers().is_empty());

        // O pai que falha vira aviso; a issue entra.
        g.glab.set_issue(&issue(8, 8, &[]));
        g.glab.set_hierarchy(HOST, PATH, 8, Some(6), &[]);
        let r = g.sync.add_issue(id, "8").unwrap();
        assert!(r.ancestors.is_empty());
        let w = r.warning.unwrap();
        assert!(w.contains("o pai deep-ion-ai/demo#6 não foi lido"), "{w}");
        assert_eq!(g.numbers(), vec![8]);
    }

    #[test]
    fn recorte_do_gitlab() {
        let cfg = tracker(|_| {});
        let input = |mark: Option<(i64, String)>, last_ok: Option<i64>| {
            let mut i = TrackerInput::empty();
            i.mark = mark;
            i.last_ok_at = last_ok;
            i
        };
        let now = 10 * FULL_EVERY_MS;
        let p = plan(&cfg, PATH, HOST, &input(None, None), now);
        assert!(p.prune && p.mark.is_some() && !p.reread_all);
        assert_eq!(p.query.updated_after, None);
        assert_eq!(p.query.limit, Some(100));

        let fp = p.mark.unwrap().split_once(' ').unwrap().1.to_string();
        let last = now - 60_000;
        let p = plan(
            &cfg,
            PATH,
            HOST,
            &input(Some((last, fp.clone())), Some(last)),
            now,
        );
        assert!(!p.prune && p.mark.is_none());
        assert_eq!(p.query.updated_after, Some(last - 5 * 60_000));
        assert_eq!(p.query.limit, Some(100));

        // Label de épico: relê; limite: só o filtro.
        let epic = tracker(|t| t.epic_label = "épico".into());
        let p = plan(
            &epic,
            PATH,
            HOST,
            &input(Some((last, fp.clone())), Some(last)),
            now,
        );
        assert!(p.reread_all && !p.filter_changed && p.mark.is_some());
        let limit = tracker(|t| t.max_issues = 50);
        let p = plan(
            &limit,
            PATH,
            HOST,
            &input(Some((last, fp.clone())), Some(last)),
            now,
        );
        assert!(!p.reread_all && p.filter_changed);
        assert_eq!(p.query.limit, Some(50));
        // A ordem e a caixa das labels do filtro não mudam a marca.
        let a = tracker(|t| t.labels = vec!["B".into(), "a".into()]);
        let b = tracker(|t| t.labels = vec!["a".into(), "b".into()]);
        assert_eq!(filter_fingerprint(&a), filter_fingerprint(&b));
    }
}
