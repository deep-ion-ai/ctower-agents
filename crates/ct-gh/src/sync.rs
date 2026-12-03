//! Busca de um projeto no GitHub (spec §7.5), sem tocar no ledger: o
//! resultado é um `GithubSnapshot` que `Ledger::apply_github` aplica numa
//! transação. Assim o lock do ledger nunca é segurado durante a rede.

use crate::{time, Fetched, GhClient, GhError};
use ct_core::branch::issue_number_from_branch;
use ct_core::{PrState, WorkItemKind, WorkItemStatus};
use ct_ledger::{
    project_key, CheckSource, ChecksRead, GithubSnapshot, GoneIssue, IssueMeta, IssueRow, Ledger,
    PrCheck, PrChecks, PrChecksFetch, PrChecksSnapshot, PrRow, Project, WorkItem,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Janela das issues fechadas (spec §7.5).
const CLOSED_WINDOW_MS: i64 = 30 * 86_400_000;

/// Versão do que `issue_row` extrai de cada issue. Subir o número faz o
/// próximo ciclo ler as issues sem os ETags gravados (uma vez), para que as
/// que não mudaram no GitHub ganhem o que a leitura passou a extrair, como o
/// `MIRROR_VERSION` do Jira: 1 = com os metadados (`meta`, #70); 2 = com os
/// responsáveis (`assignees`, #149); 3 = com os checks do head dos PRs
/// (#129): a releitura traz também, sem ETag, o PR da branch de integração
/// do modo autônomo, que não fica no `pr_cache` e cujo head os checks
/// precisam conhecer; 4 = com o hash do corpo (`body_hash`, #397).
pub const MIRROR_VERSION: i64 = 4;

/// Chave, no `gh_etag`, da `MIRROR_VERSION` com que o espelho do projeto foi
/// lido por último. Ausente = espelho anterior à versão 1.
pub fn mirror_key(owner: &str, repo: &str) -> String {
    format!("gh:mirror:{}", project_key(owner, repo))
}

/// O que a busca precisa do ledger, lido de uma vez (lock curto).
#[derive(Debug, Clone)]
pub struct SyncInput {
    pub project: Project,
    /// Work items com branch e ainda não concluídos (os PRs a observar).
    /// Quem aguarda o épico fica de fora: o PR dele já foi mesclado na
    /// branch do épico, e o que falta vem do PR do épico (#454).
    pub work_items: Vec<WorkItem>,
    /// Épicos abertos já conhecidos no cache.
    pub open_epics: Vec<i64>,
    /// `sub-issue → épico` do cache: o PR para a branch de um épico só vale
    /// para uma sub-issue dele (#454).
    pub parents: HashMap<i64, i64>,
    /// ETags gravados das consultas desta rodada. Sem os das issues quando
    /// `mirror_stale`.
    pub etags: HashMap<String, String>,
    /// O espelho foi lido com outra `MIRROR_VERSION`: as consultas de issues
    /// (e a do PR da branch de integração) vão sem ETag e o snapshot grava a
    /// versão atual.
    pub mirror_stale: bool,
    /// Todos os PRs abertos no espelho: relidos pelo número a cada rodada
    /// (#349), seja qual for o work item, e com os checks do head lidos
    /// mesmo quando o PR vem em `304` (#129).
    pub open_prs: Vec<PrRow>,
    /// Checks gravados no espelho, por número do PR: o SHA e os ETags da
    /// leitura anterior.
    pub checks: HashMap<i64, PrChecks>,
    pub now_ms: i64,
}

impl SyncInput {
    pub fn load(l: &Ledger, project_id: i64, now_ms: i64) -> ct_ledger::Result<Self> {
        let project = l.get_project(project_id)?;
        // O PR aberto do concluído é relido pelo número (#349): o work item
        // sai da observação como os outros.
        let work_items: Vec<WorkItem> = l
            .list_work_items(project_id)?
            .into_iter()
            .filter(|w| w.branch.is_some() && w.status != WorkItemStatus::Concluido)
            .collect();
        let mirror = Mirror {
            issues: l.list_issues(project_id)?,
            open_prs: l.open_prs(project_id)?,
            checks: l.list_pr_checks(project_id)?,
        };
        Self::build(project, work_items, mirror, now_ms, |k| l.etag(k))
    }

    pub fn build(
        project: Project,
        mut work_items: Vec<WorkItem>,
        mirror: Mirror,
        now_ms: i64,
        etag: impl Fn(&str) -> ct_ledger::Result<Option<String>>,
    ) -> ct_ledger::Result<Self> {
        work_items.retain(|w| w.status != WorkItemStatus::AguardandoEpico);
        let issues = &mirror.issues;
        let open_prs = mirror.open_prs;
        let checks = mirror
            .checks
            .into_iter()
            .map(|c| (c.pr_number, c))
            .collect();
        let open_epics: Vec<i64> = issues
            .iter()
            .filter(|i| i.has_sub_issues && i.state == "open")
            .map(|i| i.gh_number)
            .collect();
        let (o, r) = (&project.gh_owner, &project.gh_repo);
        let mirror_stale = etag(&mirror_key(o, r))? != Some(MIRROR_VERSION.to_string());
        let mut paths = Vec::new();
        // Espelho de outra versão: as issues vêm inteiras, sem `304`.
        if !mirror_stale {
            paths.push(issues_path(o, r, "open", None));
            paths.push(issues_path(o, r, "closed", Some(&closed_since(now_ms))));
            paths.extend(open_epics.iter().map(|n| sub_issues_path(o, r, *n)));
        }
        paths.extend(
            work_items
                .iter()
                .filter_map(|w| w.branch.as_deref())
                .map(|b| pulls_path(o, r, b)),
        );
        // PRs para a branch de cada épico em andamento: os das sub-issues.
        paths.extend(epic_branches(&work_items).map(|(_, b)| pulls_base_path(o, r, b)));
        // PR da branch de integração do modo autônomo para a base (#181).
        // Na releitura, sem ETag: o head dele só vem na listagem (#129).
        if !mirror_stale {
            paths.extend(autonomy_branch(&project).map(|(b, _)| pulls_path(o, r, &b)));
        }
        // Cada PR aberto do espelho, pelo número (#349).
        paths.extend(open_prs.iter().map(|p| pull_path(o, r, p.number)));
        let mut etags = HashMap::new();
        for p in paths {
            if let Some(e) = etag(&p)? {
                etags.insert(p, e);
            }
        }
        let parents = issues
            .iter()
            .filter_map(|i| Some((i.gh_number, i.parent_number?)))
            .collect();
        Ok(SyncInput {
            open_prs,
            project,
            work_items,
            open_epics,
            parents,
            etags,
            mirror_stale,
            checks,
            now_ms,
        })
    }
}

/// O espelho lido para a entrada do sync.
pub struct Mirror {
    pub issues: Vec<IssueRow>,
    pub open_prs: Vec<PrRow>,
    pub checks: Vec<PrChecks>,
}

/// `since` das issues fechadas: início do dia UTC de 30 dias atrás (estável
/// ao longo do dia, para o ETag servir entre ciclos).
pub fn closed_since(now_ms: i64) -> String {
    time::day_start_utc(now_ms - CLOSED_WINDOW_MS)
}

pub fn issues_path(owner: &str, repo: &str, state: &str, since: Option<&str>) -> String {
    let mut p = format!("/repos/{owner}/{repo}/issues?state={state}&per_page=100");
    if let Some(s) = since {
        p.push_str("&since=");
        p.push_str(&encode(s));
    }
    p
}

pub fn sub_issues_path(owner: &str, repo: &str, number: i64) -> String {
    format!("/repos/{owner}/{repo}/issues/{number}/sub_issues?per_page=100")
}

pub fn pulls_path(owner: &str, repo: &str, branch: &str) -> String {
    format!(
        "/repos/{owner}/{repo}/pulls?state=all&head={}&per_page=100",
        encode(&format!("{owner}:{branch}"))
    )
}

/// Um PR pelo número (#349): a releitura dos abertos do espelho, que não
/// depende da branch.
pub fn pull_path(owner: &str, repo: &str, number: i64) -> String {
    format!("/repos/{owner}/{repo}/pulls/{number}")
}

/// PRs abertos `head → base` (o PR rascunho da branch de integração do modo
/// autônomo, #181).
pub fn open_pulls_path(owner: &str, repo: &str, head: &str, base: &str) -> String {
    format!(
        "/repos/{owner}/{repo}/pulls?state=open&head={}&base={}&per_page=100",
        encode(&format!("{owner}:{head}")),
        encode(base)
    )
}

/// Check runs do commit `sha` (#129). Sem `filter`: o padrão (`latest`)
/// traz só a execução mais recente de cada check.
pub fn check_runs_path(owner: &str, repo: &str, sha: &str) -> String {
    format!(
        "/repos/{owner}/{repo}/commits/{}/check-runs?per_page=100",
        encode(sha)
    )
}

/// Status combinado do commit `sha` (#129): o último de cada `context`.
pub fn commit_status_path(owner: &str, repo: &str, sha: &str) -> String {
    format!(
        "/repos/{owner}/{repo}/commits/{}/status?per_page=100",
        encode(sha)
    )
}

/// Log de um job do GitHub Actions (redireciona para o arquivo).
pub fn job_logs_path(owner: &str, repo: &str, job_id: i64) -> String {
    format!("/repos/{owner}/{repo}/actions/jobs/{job_id}/logs")
}

/// PRs (todos os estados) cuja base é `branch`: os das sub-issues para a
/// branch do épico (#454).
pub fn pulls_base_path(owner: &str, repo: &str, branch: &str) -> String {
    format!(
        "/repos/{owner}/{repo}/pulls?state=all&base={}&per_page=100",
        encode(branch)
    )
}

/// `(branch de integração, base)` do modo autônomo do projeto (#181), se o
/// modo já foi configurado: o PR dela para a base conclui as issues que
/// entraram nela.
fn autonomy_branch(project: &Project) -> Option<(String, String)> {
    let a = &project.autonomy;
    (!a.is_default()).then(|| {
        (
            a.branch().to_string(),
            a.base(&project.base_branch).to_string(),
        )
    })
}

/// Épicos com branch entre os work items observados: `(work item, branch)`.
fn epic_branches(work_items: &[WorkItem]) -> impl Iterator<Item = (&WorkItem, &str)> {
    work_items
        .iter()
        .filter(|w| w.kind == WorkItemKind::Epic)
        .filter_map(|w| Some((w, w.branch.as_deref()?)))
}

/// Sub-issue de um PR para a branch do épico `epic`: o `n` do head
/// `<tipo>/<n>-<slug>`, se `n` é sub-issue do épico (#454). Head sem número,
/// ou de issue que não é filha do épico, fica de fora.
pub fn sub_issue_of_head(head: &str, epic: i64, parents: &HashMap<i64, i64>) -> Option<i64> {
    let n = issue_number_from_branch(head)?;
    (parents.get(&n) == Some(&epic)).then_some(n)
}

/// Percent-encoding de um valor de query (tudo fora de `A-Za-z0-9-._~`).
pub(crate) fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Issue da API → linha do cache; `None` para PRs (que também vêm em
/// `/issues`) e objetos incompletos.
pub fn issue_row(v: &Value) -> Option<IssueRow> {
    if v.get("pull_request").is_some() {
        return None;
    }
    Some(IssueRow {
        gh_number: v.get("number")?.as_i64()?,
        title: v.get("title")?.as_str()?.to_string(),
        state: v.get("state")?.as_str()?.to_string(),
        labels: v
            .get("labels")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.get("name").and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        parent_number: v
            .get("parent_issue_url")
            .and_then(Value::as_str)
            .and_then(|u| u.rsplit('/').next()?.parse().ok()),
        has_sub_issues: v
            .pointer("/sub_issues_summary/total")
            .and_then(Value::as_i64)
            .is_some_and(|t| t > 0),
        url: v.get("html_url")?.as_str()?.to_string(),
        updated_at: v
            .get("updated_at")
            .and_then(Value::as_str)
            .and_then(time::parse_rfc3339)
            .unwrap_or(0),
        meta: issue_meta(v),
        assignees: assignee_logins(v),
        body_hash: Some(ct_core::body_hash(
            v.get("body").and_then(Value::as_str).unwrap_or(""),
        )),
        ..Default::default()
    })
}

/// `login` de cada um de `assignees` (#149), na ordem da API, sem vazios.
pub fn assignee_logins(v: &Value) -> Vec<String> {
    v.get("assignees")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|u| u.get("login").and_then(Value::as_str))
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Metadados da issue para a tela, na ordem e sem os vazios: Situação,
/// Tipo (issue types), Responsável e Criador. Prioridade não existe no
/// GitHub.
pub fn issue_meta(v: &Value) -> Vec<IssueMeta> {
    let login = |u: &Value| {
        u.get("login")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
    };
    let assignees = v
        .get("assignees")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(login).collect::<Vec<_>>().join(", "));
    let ty = v
        .pointer("/type/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(String::from);
    [
        ("state", "Situação", state_text(v)),
        ("type", "Tipo", ty),
        ("assignees", "Responsável", assignees),
        ("user", "Criador", v.get("user").and_then(login)),
    ]
    .into_iter()
    .filter_map(|(field, label, value)| {
        Some(IssueMeta {
            field: field.into(),
            label: label.into(),
            value: value.filter(|s| !s.is_empty())?,
        })
    })
    .collect()
}

/// `state` mais `state_reason` → Situação. Motivo desconhecido no fechamento
/// fica só "fechada".
fn state_text(v: &Value) -> Option<String> {
    let reason = v.get("state_reason").and_then(Value::as_str);
    let text = match (v.get("state")?.as_str()?, reason) {
        ("open", Some("reopened")) => "reaberta",
        ("open", _) => "aberta",
        ("closed", Some("completed")) => "fechada (concluída)",
        ("closed", Some("not_planned")) => "fechada (não planejada)",
        ("closed", Some("duplicate")) => "fechada (duplicada)",
        ("closed", _) => "fechada",
        (other, _) => other,
    };
    Some(text.to_string())
}

/// PR da API → linha do cache, ligado ao work item da branch.
pub fn pr_row(v: &Value, work_item_id: i64) -> Option<PrRow> {
    let state = if v.get("merged_at").is_some_and(|m| !m.is_null()) {
        PrState::Merged
    } else if v.get("state")?.as_str()? == "open" {
        PrState::Open
    } else {
        PrState::Closed
    };
    Some(PrRow {
        number: v.get("number")?.as_i64()?,
        work_item_id,
        head: v.pointer("/head/ref")?.as_str()?.to_string(),
        base: v.pointer("/base/ref")?.as_str()?.to_string(),
        state,
        url: v.get("html_url")?.as_str()?.to_string(),
        updated_at: v
            .get("updated_at")
            .and_then(Value::as_str)
            .and_then(time::parse_rfc3339)
            .unwrap_or(0),
        head_sha: v
            .pointer("/head/sha")
            .and_then(Value::as_str)
            .map(String::from),
    })
}

/// Busca o projeto: issues abertas e fechadas na janela, filhas dos épicos
/// abertos, PRs das branches dos work items e PRs das sub-issues para a
/// branch de cada épico; por fim, pelo número, os PRs abertos do espelho que
/// essas consultas não trouxeram (#349). Consultas em `304` não entram no
/// snapshot; os ETags novos sim. Um épico do espelho que responde `404` ou `410` nas
/// sub-issues sumiu do GitHub: entra em `gone` com as sub-issues dele que
/// também não aparecem nas listagens, e a rodada segue (#89).
pub fn fetch(api: &GhClient, input: &SyncInput) -> Result<GithubSnapshot, GhError> {
    let (o, r) = (&input.project.gh_owner, &input.project.gh_repo);
    let mut etags = Vec::new();
    // Releitura forçada: a versão entra com os ETags, gravada só se a
    // rodada inteira aplicar.
    if input.mirror_stale {
        etags.push((mirror_key(o, r), MIRROR_VERSION.to_string()));
    }
    // `etag = false`: consulta sem o ETag gravado (resposta inteira).
    let mut get = |path: String, etag: bool| -> Result<Option<Vec<Value>>, GhError> {
        let inm = input.etags.get(&path).filter(|_| etag).map(String::as_str);
        match api.get_all(&path, inm)? {
            Fetched::NotModified => Ok(None),
            Fetched::Modified { body, etag } => {
                if let Some(e) = etag {
                    etags.push((path, e));
                }
                Ok(Some(body))
            }
        }
    };

    // Última ocorrência vence; as filhas de `sub_issues` vêm depois das listagens.
    let mut issues: BTreeMap<i64, IssueRow> = BTreeMap::new();
    let since = closed_since(input.now_ms);
    let listings = [
        issues_path(o, r, "open", None),
        issues_path(o, r, "closed", Some(&since)),
    ];
    // Listagens em `304`: só se sabe quais issues elas trazem relendo-as.
    let mut not_modified = Vec::new();
    for path in &listings {
        match get(path.clone(), true)? {
            None => not_modified.push(path.clone()),
            Some(body) => {
                for v in body {
                    if let Some(row) = issue_row(&v) {
                        issues.insert(row.gh_number, row);
                    }
                }
            }
        }
    }

    let epics: BTreeSet<i64> = input
        .open_epics
        .iter()
        .copied()
        .chain(
            issues
                .values()
                .filter(|i| i.has_sub_issues && i.state == "open")
                .map(|i| i.gh_number),
        )
        .collect();
    // Épicos do espelho que não existem mais no GitHub (#89): `(número, erro)`.
    let mut gone_epics: Vec<(i64, GhError)> = Vec::new();
    for epic in epics {
        let body = match get(sub_issues_path(o, r, epic), true) {
            Ok(body) => body,
            // Apagado (`410`) ou transferido / sem acesso (`404`): só o
            // épico que veio do espelho e não apareceu nas listagens desta
            // rodada. Os outros erros cancelam a rodada como sempre.
            Err(
                e @ GhError::Http {
                    status: 404 | 410, ..
                },
            ) if input.open_epics.contains(&epic) && !issues.contains_key(&epic) => {
                gone_epics.push((epic, e));
                continue;
            }
            Err(e) => return Err(e),
        };
        for v in body.unwrap_or_default() {
            if let Some(mut row) = issue_row(&v) {
                row.parent_number = Some(epic);
                issues.insert(row.gh_number, row);
            }
        }
    }

    let mut gone = Vec::new();
    if !gone_epics.is_empty() {
        // As sub-issues saem só se também não estão nas listagens: as que
        // vieram em `304` são relidas inteiras, sem trocar o que as
        // `sub_issues` desta rodada já trouxeram.
        for path in not_modified {
            for v in get(path, false)?.unwrap_or_default() {
                if let Some(row) = issue_row(&v) {
                    issues.entry(row.gh_number).or_insert(row);
                }
            }
        }
        for (epic, err) in gone_epics {
            // Nas listagens, afinal: o erro não era de issue apagada.
            if issues.contains_key(&epic) {
                return Err(err);
            }
            let GhError::Http { status, .. } = err else {
                unreachable!("só `GhError::Http` entra em `gone_epics`")
            };
            gone.push(GoneIssue {
                gh_number: epic,
                status,
                epic: None,
            });
            let mut subs: Vec<i64> = input
                .parents
                .iter()
                .filter(|(n, p)| **p == epic && !issues.contains_key(n))
                .map(|(n, _)| *n)
                .collect();
            subs.sort_unstable();
            gone.extend(subs.into_iter().map(|n| GoneIssue {
                gh_number: n,
                status,
                epic: Some(epic),
            }));
        }
    }

    let epic_wis: Vec<(&WorkItem, &str)> = epic_branches(&input.work_items).collect();
    let mut prs = Vec::new();
    for wi in &input.work_items {
        let Some(branch) = wi.branch.as_deref() else {
            continue;
        };
        for v in get(pulls_path(o, r, branch), true)?.unwrap_or_default() {
            // PR para a branch de um épico vem da consulta pela base, abaixo.
            if let Some(row) = pr_row(&v, wi.id).filter(|p| !epic_wis.iter().any(|e| e.1 == p.base))
            {
                prs.push(row);
            }
        }
    }
    // PRs das sub-issues para a branch do épico (#454). O `work_item_id` é o
    // do épico: quem aplica cria (ou acha) o work item da sub-issue pelo head
    // e troca o id. As filhas desta rodada valem junto com as do cache.
    let mut parents = input.parents.clone();
    parents.extend(
        issues
            .values()
            .filter_map(|i| Some((i.gh_number, i.parent_number?))),
    );
    for (epic, branch) in &epic_wis {
        for v in get(pulls_base_path(o, r, branch), true)?.unwrap_or_default() {
            if let Some(row) = pr_row(&v, epic.id)
                .filter(|p| sub_issue_of_head(&p.head, epic.gh_number, &parents).is_some())
            {
                prs.push(row);
            }
        }
    }
    // O PR da branch de integração para a base (#181): não é de work item
    // (id 0, fica fora do cache); quem aplica conclui as issues dela. Na
    // releitura do espelho vem inteiro, para os checks saberem o head.
    if let Some((branch, base)) = autonomy_branch(&input.project) {
        for v in get(pulls_path(o, r, &branch), !input.mirror_stale)?.unwrap_or_default() {
            if let Some(row) = pr_row(&v, 0).filter(|p| p.base == base) {
                prs.push(row);
            }
        }
    }
    // Os PRs abertos do espelho, pelo número (#349): a descoberta acima
    // depende da branch (do work item, do épico) e de o work item estar
    // observado; o PR que ela já trouxe nesta rodada não é lido de novo.
    let found: BTreeSet<i64> = prs.iter().map(|p| p.number).collect();
    for cached in input.open_prs.iter().filter(|p| !found.contains(&p.number)) {
        let path = pull_path(o, r, cached.number);
        let inm = input.etags.get(&path).map(String::as_str);
        match api.get_one(&path, inm) {
            Ok(Fetched::NotModified) => {}
            Ok(Fetched::Modified { body, etag }) => {
                if let Some(e) = etag {
                    etags.push((path, e));
                }
                if let Some(row) = pr_row(&body, cached.work_item_id) {
                    prs.push(row);
                }
            }
            // O PR não existe mais (ou o token não o vê): fecha no espelho,
            // sem gatilho, e deixa de ser relido.
            Err(GhError::Http {
                status: 404 | 410, ..
            }) => prs.push(PrRow {
                state: PrState::Closed,
                ..cached.clone()
            }),
            Err(e) => return Err(e),
        }
    }
    // Do mais antigo ao mais novo: o PR mais recente da branch decide por último.
    prs.sort_by_key(|p| p.number);
    let pr_checks = fetch_checks(api, input, &prs)?;

    Ok(GithubSnapshot {
        project_id: input.project.id,
        issues: issues.into_values().collect(),
        prs,
        etags,
        synced_at: input.now_ms,
        gone,
        // Quem chama preenche com `GhClient::login` (#149).
        me: None,
        pr_checks: Some(pr_checks),
    })
}

/// Um PR aberto cujo head tem os checks observados.
struct CheckTarget {
    number: i64,
    head: String,
    base: String,
    sha: String,
}

/// PRs abertos com os checks a observar (#129): os abertos do espelho, com o que esta rodada trouxe por cima (aberto entra, fechado
/// ou mesclado sai), e o da branch de integração do modo autônomo, que só
/// existe na listagem desta rodada ou nos checks já gravados.
fn check_targets(input: &SyncInput, prs: &[PrRow]) -> Vec<CheckTarget> {
    let target = |p: &PrRow| {
        Some(CheckTarget {
            number: p.number,
            head: p.head.clone(),
            base: p.base.clone(),
            sha: p.head_sha.clone()?,
        })
    };
    let mut out: BTreeMap<i64, CheckTarget> = input
        .open_prs
        .iter()
        .filter_map(|p| Some((p.number, target(p)?)))
        .collect();
    if let Some((branch, base)) = autonomy_branch(&input.project) {
        for c in input.checks.values() {
            if c.head == branch && c.base == base {
                out.insert(
                    c.pr_number,
                    CheckTarget {
                        number: c.pr_number,
                        head: c.head.clone(),
                        base: c.base.clone(),
                        sha: c.head_sha.clone(),
                    },
                );
            }
        }
    }
    for p in prs {
        match target(p).filter(|_| p.state == PrState::Open) {
            Some(t) => {
                out.insert(p.number, t);
            }
            None => {
                out.remove(&p.number);
            }
        }
    }
    out.into_values().collect()
}

/// Lê os checks do head de cada PR aberto (#129): check runs e status
/// combinado, com o ETag da leitura anterior do mesmo SHA (`304` não gasta
/// cota). Um SHA igual ao anterior com todos os checks concluídos não é
/// relido. Um erro HTTP num PR (token sem permissão de checks, SHA sumido)
/// deixa os checks dele como estavam e não derruba a rodada; rede e rate
/// limit, sim.
fn fetch_checks(
    api: &GhClient,
    input: &SyncInput,
    prs: &[PrRow],
) -> Result<PrChecksSnapshot, GhError> {
    let (o, r) = (&input.project.gh_owner, &input.project.gh_repo);
    let mut out = PrChecksSnapshot::default();
    for t in check_targets(input, prs) {
        out.open.push(t.number);
        let prev = input.checks.get(&t.number).filter(|c| c.head_sha == t.sha);
        if prev.is_some_and(PrChecks::completed) {
            continue;
        }
        let read = |path: String, etag: Option<&str>, parse: fn(&Value) -> Vec<PrCheck>| {
            api.get_one(&path, etag).map(|f| match f {
                Fetched::NotModified => None,
                Fetched::Modified { body, etag } => Some(ChecksRead {
                    checks: parse(&body),
                    etag,
                }),
            })
        };
        let runs_etag = prev.and_then(|c| c.runs_etag.as_deref());
        let status_etag = prev.and_then(|c| c.status_etag.as_deref());
        let fetched = read(check_runs_path(o, r, &t.sha), runs_etag, check_runs).and_then(|runs| {
            let st = read(commit_status_path(o, r, &t.sha), status_etag, statuses)?;
            Ok((runs, st))
        });
        let (runs, statuses) = match fetched {
            Ok(v) => v,
            Err(GhError::Http { .. }) => continue,
            Err(e) => return Err(e),
        };
        if runs.is_none() && statuses.is_none() {
            continue;
        }
        out.updates.push(PrChecksFetch {
            pr_number: t.number,
            head: t.head,
            base: t.base,
            head_sha: t.sha,
            runs,
            statuses,
        });
    }
    Ok(out)
}

/// `check_runs` de `GET /commits/{sha}/check-runs` → checks.
pub fn check_runs(v: &Value) -> Vec<PrCheck> {
    v.get("check_runs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let s = |k: &str| c.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
            let conclusion = (s("status") == Some("completed"))
                .then(|| s("conclusion").map(String::from))
                .flatten();
            Some(PrCheck {
                name: s("name")?.to_string(),
                source: CheckSource::CheckRun,
                conclusion,
                url: s("html_url").or(s("details_url")).map(String::from),
                job_id: actions_job_id(c),
            })
        })
        .collect()
}

/// `statuses` de `GET /commits/{sha}/status` → checks (`pending` = em
/// andamento).
pub fn statuses(v: &Value) -> Vec<PrCheck> {
    v.get("statuses")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let s = |k: &str| c.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
            Some(PrCheck {
                name: s("context")?.to_string(),
                source: CheckSource::Status,
                conclusion: s("state").filter(|st| *st != "pending").map(String::from),
                url: s("target_url").map(String::from),
                job_id: None,
            })
        })
        .collect()
}

/// Job do Actions de um check run: o número depois de `/job/` (ou `/jobs/`)
/// no `details_url`; senão o `external_id` numérico; senão, num check run
/// do app `github-actions`, o próprio `id` (que é o do job).
pub fn actions_job_id(c: &Value) -> Option<i64> {
    let from_url = c.get("details_url").and_then(Value::as_str).and_then(|u| {
        let mut parts = u.split(['/', '?', '#']);
        parts.find(|p| *p == "job" || *p == "jobs")?;
        parts.next()?.parse().ok()
    });
    let external = || {
        c.get("external_id")
            .and_then(Value::as_str)
            .and_then(|e| e.parse().ok())
    };
    let actions = || {
        (c.pointer("/app/slug").and_then(Value::as_str) == Some("github-actions"))
            .then(|| c.get("id").and_then(Value::as_i64))
            .flatten()
    };
    from_url.or_else(external).or_else(actions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{fake_gh, FakeGitHub};
    use crate::GhConfig;
    use ct_core::WorkItemKind;
    use ct_ledger::{ChecksState, NewProject};
    use serde_json::json;

    const NOW: &str = "2026-10-15T12:00:00Z";

    fn now() -> i64 {
        time::parse_rfc3339(NOW).unwrap()
    }

    fn gh_issue(n: i64, state: &str, parent: Option<i64>, subs: i64) -> Value {
        json!({
            "number": n, "title": format!("Issue {n}"), "state": state,
            "labels": [{ "name": "enhancement" }],
            "html_url": format!("https://github.com/o/r/issues/{n}"),
            "updated_at": "2026-10-14T10:00:00Z",
            "parent_issue_url": parent.map(|p| format!("https://api.github.com/repos/o/r/issues/{p}")),
            "sub_issues_summary": { "total": subs, "completed": 0, "percent_completed": 0 },
        })
    }

    fn gh_pr(n: i64, state: &str, merged: bool, head: &str) -> Value {
        gh_pr_base(n, state, merged, head, "develop")
    }

    fn gh_pr_base(n: i64, state: &str, merged: bool, head: &str, base: &str) -> Value {
        json!({
            "number": n, "state": state,
            "merged_at": if merged { json!("2026-10-15T11:00:00Z") } else { Value::Null },
            "head": { "ref": head, "sha": format!("sha-{n}") }, "base": { "ref": base },
            "html_url": format!("https://github.com/o/r/pull/{n}"),
            "updated_at": "2026-10-15T11:00:00Z",
        })
    }

    struct Env {
        _d: tempfile::TempDir,
        gh: FakeGitHub,
        api: GhClient,
        l: Ledger,
        project: i64,
    }

    impl Env {
        fn new() -> Self {
            let d = tempfile::tempdir().unwrap();
            let gh = FakeGitHub::start("tok");
            let bin = fake_gh(d.path(), "tok");
            let api = GhClient::new(
                GhConfig::new(&gh.url(), bin.to_str().unwrap())
                    .with_token_timeout(crate::fake::FAKE_GH_TOKEN_TIMEOUT),
            );
            let l = Ledger::open_in_memory().unwrap();
            let project = l
                .add_project(&NewProject {
                    name: "r".into(),
                    gh_owner: "o".into(),
                    gh_repo: "r".into(),
                    repo_path: "/r".into(),
                    base_branch: "develop".into(),
                    protected_branches: vec!["develop".into()],
                })
                .unwrap()
                .id;
            // Por padrão tudo vazio.
            gh.set(&issues_path("o", "r", "open", None), json!([]));
            gh.set(
                &issues_path("o", "r", "closed", Some(&closed_since(now()))),
                json!([]),
            );
            Env {
                _d: d,
                gh,
                api,
                l,
                project,
            }
        }

        fn sync(&self) -> ct_ledger::GithubApplied {
            let input = SyncInput::load(&self.l, self.project, now()).unwrap();
            let snap = fetch(&self.api, &input).unwrap();
            self.l.apply_github(&snap).unwrap()
        }
    }

    #[test]
    fn caminhos_e_janela() {
        assert_eq!(closed_since(now()), "2026-09-15T00:00:00Z");
        assert_eq!(
            issues_path("o", "r", "closed", Some("2026-09-15T00:00:00Z")),
            "/repos/o/r/issues?state=closed&per_page=100&since=2026-09-15T00%3A00%3A00Z"
        );
        assert_eq!(
            pulls_path("o", "r", "feat/2-x"),
            "/repos/o/r/pulls?state=all&head=o%3Afeat%2F2-x&per_page=100"
        );
        assert_eq!(pull_path("o", "r", 42), "/repos/o/r/pulls/42");
        assert_eq!(
            pulls_base_path("o", "r", "wip/1-x"),
            "/repos/o/r/pulls?state=all&base=wip%2F1-x&per_page=100"
        );
    }

    #[test]
    fn head_para_sub_issue_do_epico() {
        let parents = HashMap::from([(2, 1), (3, 9)]);
        assert_eq!(sub_issue_of_head("feat/2-x", 1, &parents), Some(2));
        assert_eq!(sub_issue_of_head("fix/2", 1, &parents), Some(2));
        // Filha de outro épico, fora do cache e head sem número.
        assert_eq!(sub_issue_of_head("feat/3-y", 1, &parents), None);
        assert_eq!(sub_issue_of_head("feat/4-z", 1, &parents), None);
        assert_eq!(sub_issue_of_head("fix/teste-instavel", 1, &parents), None);
    }

    /// Sem épico com branch em andamento, nenhuma consulta pela base: um
    /// épico sem branch e uma issue com branch só geram as de sempre.
    #[test]
    fn sem_epico_com_branch_nao_ha_consulta_pela_base() {
        let e = Env::new();
        e.l.ensure_work_item(e.project, 1, WorkItemKind::Epic)
            .unwrap();
        let wi =
            e.l.ensure_work_item(e.project, 2, WorkItemKind::Issue)
                .unwrap();
        e.l.set_work_item_branch(wi.id, "feat/2-x", "/wt").unwrap();
        e.gh.set(&pulls_path("o", "r", "feat/2-x"), json!([]));
        e.sync();
        let paths: Vec<String> = e.gh.requests().into_iter().map(|(p, _)| p).collect();
        assert_eq!(paths.len(), 3, "{paths:?}");
        assert!(paths.iter().all(|p| !p.contains("base=")), "{paths:?}");
    }

    /// #454: os PRs para a branch do épico, com ETag, viram os das
    /// sub-issues; o merge do épico conclui quem o aguarda.
    #[test]
    fn prs_das_sub_issues_pela_branch_do_epico() {
        let e = Env::new();
        let epic =
            e.l.ensure_work_item(e.project, 1, WorkItemKind::Epic)
                .unwrap();
        e.l.set_work_item_branch(epic.id, "wip/1-e", "/wt/wip__1-e")
            .unwrap();
        e.gh.set(
            &issues_path("o", "r", "open", None),
            json!([
                gh_issue(1, "open", None, 3),
                gh_issue(2, "open", Some(1), 0),
                gh_issue(3, "open", Some(1), 0),
                gh_issue(5, "open", None, 0)
            ]),
        );
        e.gh.set(
            &sub_issues_path("o", "r", 1),
            json!([
                gh_issue(2, "open", Some(1), 0),
                gh_issue(3, "open", Some(1), 0)
            ]),
        );
        let base = pulls_base_path("o", "r", "wip/1-e");
        let head = pulls_path("o", "r", "wip/1-e");
        e.gh.set(&head, json!([]));
        e.gh.set(
            &base,
            json!([
                gh_pr_base(44, "closed", true, "feat/2-a", "wip/1-e"),
                gh_pr_base(43, "open", false, "feat/3-b", "wip/1-e"),
                gh_pr_base(42, "closed", true, "fix/teste-instavel", "wip/1-e"),
                gh_pr_base(41, "closed", true, "feat/5-c", "wip/1-e")
            ]),
        );
        let r = e.sync();
        assert_eq!(r.prs, 2);
        let w2 = e.l.find_work_item(e.project, 2).unwrap().unwrap();
        let w3 = e.l.find_work_item(e.project, 3).unwrap().unwrap();
        assert_eq!(
            r.status_changes,
            vec![(w2.id, WorkItemStatus::AguardandoEpico)]
        );
        assert_eq!(
            (w2.branch.as_deref(), w3.branch.as_deref(), w3.status),
            (Some("feat/2-a"), Some("feat/3-b"), WorkItemStatus::Backlog)
        );
        assert!(e.l.find_work_item(e.project, 5).unwrap().is_none());
        assert_eq!(
            e.l.get_work_item(epic.id).unwrap().status,
            WorkItemStatus::Backlog
        );

        // Ciclo seguinte: a base vai com ETag; a 3 (PR aberto) é consultada
        // pelo head, e a 2, que aguarda o épico, não. O PR da 3 achado pelo
        // head fica de fora: o que é para a branch do épico vem pela base.
        e.gh.set(
            &pulls_path("o", "r", "feat/3-b"),
            json!([gh_pr_base(43, "open", false, "feat/3-b", "wip/1-e")]),
        );
        // A base em `304`: o 43, aberto no espelho, é relido pelo número
        // (#349), sem mudança.
        e.gh.set(
            &pull_path("o", "r", 43),
            gh_pr_base(43, "open", false, "feat/3-b", "wip/1-e"),
        );
        e.gh.clear_requests();
        let r = e.sync();
        // Só o 43 relido pelo número (a primeira vez, sem ETag), sem gatilho.
        assert!(r.status_changes.is_empty() && r.prs == 1, "{r:?}");
        let reqs = e.gh.requests();
        assert!(reqs.iter().any(|(p, inm)| *p == base && inm.is_some()));
        assert!(reqs.iter().all(|(p, _)| !p.contains("feat%2F2-a")));
        assert_eq!(
            e.l.find_work_item(e.project, 3).unwrap().unwrap().status,
            WorkItemStatus::Backlog
        );

        // O PR do épico entra na base: o épico e a 2 concluem; a 3 não.
        e.gh.set(&head, json!([gh_pr(60, "closed", true, "wip/1-e")]));
        let r = e.sync();
        assert_eq!(
            r.status_changes,
            vec![
                (epic.id, WorkItemStatus::Concluido),
                (w2.id, WorkItemStatus::Concluido)
            ]
        );
        assert_eq!(
            e.l.list_events(w2.id, 1).unwrap()[0].uid,
            "gh:pr:o/r#60:merged:sub:2"
        );
        // Épico concluído: a branch dele deixa de ser consultada pela base.
        e.gh.clear_requests();
        e.sync();
        assert!(e.gh.requests().iter().all(|(p, _)| *p != base));
    }

    #[test]
    fn issues_subissues_e_descarte_de_prs() {
        let e = Env::new();
        let mut pr_na_listagem = gh_issue(9, "open", None, 0);
        pr_na_listagem["pull_request"] = json!({ "url": "x" });
        e.gh.set(
            &issues_path("o", "r", "open", None),
            json!([
                gh_issue(1, "open", None, 2),
                gh_issue(2, "open", Some(1), 0),
                pr_na_listagem
            ]),
        );
        e.gh.set(
            &issues_path("o", "r", "closed", Some(&closed_since(now()))),
            json!([gh_issue(3, "closed", None, 0)]),
        );
        // A filha 4 fechou há muito tempo: só aparece em sub_issues.
        e.gh.set(
            &sub_issues_path("o", "r", 1),
            json!([
                gh_issue(2, "open", Some(1), 0),
                gh_issue(4, "closed", None, 0)
            ]),
        );
        let r = e.sync();
        assert_eq!(r.issues, 4);
        let issues = e.l.list_issues(e.project).unwrap();
        let resumo: Vec<_> = issues
            .iter()
            .map(|i| {
                (
                    i.gh_number,
                    i.state.as_str(),
                    i.parent_number,
                    i.has_sub_issues,
                )
            })
            .collect();
        assert_eq!(
            resumo,
            vec![
                (1, "open", None, true),
                (2, "open", Some(1), false),
                (3, "closed", None, false),
                (4, "closed", Some(1), false),
            ]
        );
        assert_eq!(issues[0].labels, vec!["enhancement"]);
        assert_eq!(
            issues[0].updated_at,
            time::parse_rfc3339("2026-10-14T10:00:00Z").unwrap()
        );

        // Segunda rodada: tudo em 304, nada a aplicar.
        e.gh.clear_requests();
        let input = SyncInput::load(&e.l, e.project, now()).unwrap();
        let snap = fetch(&e.api, &input).unwrap();
        assert!(snap.issues.is_empty() && snap.prs.is_empty() && snap.etags.is_empty());
        let reqs = e.gh.requests();
        assert_eq!(reqs.len(), 3);
        assert!(reqs.iter().all(|(_, inm)| inm.is_some()));
    }

    #[test]
    fn pr_aberto_e_depois_mesclado() {
        let e = Env::new();
        let wi =
            e.l.ensure_work_item(e.project, 2, WorkItemKind::Issue)
                .unwrap();
        e.l.set_work_item_branch(wi.id, "feat/2-x", "/wt/feat__2-x")
            .unwrap();
        let pulls = pulls_path("o", "r", "feat/2-x");
        e.gh.set(&pulls, json!([]));
        assert!(e.sync().status_changes.is_empty());

        e.gh.set(&pulls, json!([gh_pr(30, "open", false, "feat/2-x")]));
        assert_eq!(
            e.sync().status_changes,
            vec![(wi.id, WorkItemStatus::EmRevisao)]
        );
        // Ciclo seguinte sem mudança no GitHub: 304, nada muda.
        assert!(e.sync().status_changes.is_empty());

        e.gh.set(&pulls, json!([gh_pr(30, "closed", true, "feat/2-x")]));
        assert_eq!(
            e.sync().status_changes,
            vec![(wi.id, WorkItemStatus::Concluido)]
        );
        let prs = e.l.prs_for_work_item(wi.id).unwrap();
        assert_eq!((prs[0].number, prs[0].state), (30, PrState::Merged));
        // O head do PR vem da mesma listagem (#286).
        assert_eq!(prs[0].head_sha.as_deref(), Some("sha-30"));
        // Concluído: a branch deixa de ser consultada.
        e.gh.clear_requests();
        e.sync();
        assert!(e.gh.requests().iter().all(|(p, _)| !p.contains("/pulls")));
    }

    #[test]
    fn pr_reaberto_em_novo_numero_e_fechado_sem_merge() {
        let e = Env::new();
        let wi =
            e.l.ensure_work_item(e.project, 2, WorkItemKind::Issue)
                .unwrap();
        e.l.set_work_item_branch(wi.id, "feat/2-x", "/wt").unwrap();
        let pulls = pulls_path("o", "r", "feat/2-x");
        // A API lista do mais novo para o mais antigo.
        e.gh.set(
            &pulls,
            json!([
                gh_pr(31, "open", false, "feat/2-x"),
                gh_pr(30, "closed", false, "feat/2-x")
            ]),
        );
        assert_eq!(
            e.sync().status_changes,
            vec![(wi.id, WorkItemStatus::EmRevisao)]
        );
        assert_eq!(e.l.prs_for_work_item(wi.id).unwrap().len(), 2);
    }

    fn meta(v: &Value) -> Vec<(String, String, String)> {
        issue_row(v)
            .unwrap()
            .meta
            .into_iter()
            .map(|m| (m.field, m.label, m.value))
            .collect()
    }

    fn m(field: &str, label: &str, value: &str) -> (String, String, String) {
        (field.into(), label.into(), value.into())
    }

    /// #397: o hash do corpo muda com o texto e só com ele (o `updated_at`,
    /// que comentário e PR ligado mexem, não entra); sem corpo, é o do vazio.
    #[test]
    fn hash_do_corpo_da_issue() {
        let mut v = gh_issue(1, "open", None, 0);
        v["body"] = "Corpo A".into();
        let a = issue_row(&v).unwrap().body_hash.unwrap();
        v["updated_at"] = "2026-12-01T10:00:00Z".into();
        v["comments"] = json!(7);
        assert_eq!(issue_row(&v).unwrap().body_hash.unwrap(), a);
        v["body"] = "Corpo B".into();
        assert_ne!(issue_row(&v).unwrap().body_hash.unwrap(), a);
        v["body"] = Value::Null;
        let vazio = issue_row(&v).unwrap().body_hash.unwrap();
        v.as_object_mut().unwrap().remove("body");
        assert_eq!(issue_row(&v).unwrap().body_hash.unwrap(), vazio);
    }

    /// #149: os `login` de `assignees`, um, vários ou nenhum.
    #[test]
    fn responsaveis_pelo_login() {
        let mut v = gh_issue(1, "open", None, 0);
        v["assignees"] = json!([{ "login": "fulano" }]);
        assert_eq!(issue_row(&v).unwrap().assignees, ["fulano"]);
        v["assignees"] = json!([{ "login": "fulano" }, { "login": "Beltrano" }, { "id": 3 }]);
        let r = issue_row(&v).unwrap();
        assert_eq!(r.assignees, ["fulano", "Beltrano"]);
        assert!(ct_core::is_assignee(&r.assignees, "beltrano"));
        v["assignees"] = json!([]);
        assert!(issue_row(&v).unwrap().assignees.is_empty());
        v.as_object_mut().unwrap().remove("assignees");
        assert!(issue_row(&v).unwrap().assignees.is_empty());
    }

    /// #70: Situação, Tipo, Responsável e Criador, nessa ordem.
    #[test]
    fn metadados_com_assignees_e_tipo() {
        let mut v = gh_issue(1, "closed", None, 0);
        v["state_reason"] = json!("completed");
        v["type"] = json!({ "id": 7, "name": "Bug", "color": "red" });
        v["assignees"] = json!([{ "login": "ana" }, { "login": "bia" }]);
        v["user"] = json!({ "login": "carlos" });
        assert_eq!(
            meta(&v),
            vec![
                m("state", "Situação", "fechada (concluída)"),
                m("type", "Tipo", "Bug"),
                m("assignees", "Responsável", "ana, bia"),
                m("user", "Criador", "carlos"),
            ]
        );
    }

    /// Sem assignee e sem tipo (`type` nulo, ausente ou sem nome), os
    /// campos ficam de fora.
    #[test]
    fn metadados_sem_assignee_e_sem_tipo() {
        let mut v = gh_issue(1, "open", None, 0);
        v["state_reason"] = Value::Null;
        v["type"] = Value::Null;
        v["assignees"] = json!([]);
        v["user"] = json!({ "login": "carlos" });
        let esperado = vec![
            m("state", "Situação", "aberta"),
            m("user", "Criador", "carlos"),
        ];
        assert_eq!(meta(&v), esperado);
        v.as_object_mut().unwrap().remove("type");
        v.as_object_mut().unwrap().remove("assignees");
        assert_eq!(meta(&v), esperado);
        v["type"] = json!({ "name": " " });
        assert_eq!(meta(&v), esperado);
        // Sem nada além do estado.
        assert_eq!(
            meta(&gh_issue(1, "open", None, 0)),
            vec![m("state", "Situação", "aberta")]
        );
    }

    #[test]
    fn situacao_por_state_e_state_reason() {
        let casos = [
            ("open", Value::Null, "aberta"),
            ("open", json!("reopened"), "reaberta"),
            ("closed", json!("completed"), "fechada (concluída)"),
            ("closed", json!("not_planned"), "fechada (não planejada)"),
            ("closed", json!("duplicate"), "fechada (duplicada)"),
            ("closed", Value::Null, "fechada"),
            ("closed", json!("outro"), "fechada"),
        ];
        for (state, reason, texto) in casos {
            let mut v = gh_issue(1, state, None, 0);
            v["state_reason"] = reason;
            assert_eq!(meta(&v), vec![m("state", "Situação", texto)], "{state}");
        }
    }

    /// #70: um espelho lido com outra `MIRROR_VERSION` (ou anterior a ela)
    /// relê as issues sem ETag uma vez; as que não mudaram ganham `meta`.
    #[test]
    fn versao_do_espelho_forca_uma_releitura() {
        let e = Env::new();
        let open = issues_path("o", "r", "open", None);
        let closed = issues_path("o", "r", "closed", Some(&closed_since(now())));
        let mut v = gh_issue(1, "open", None, 0);
        v["user"] = json!({ "login": "carlos" });
        e.gh.set(&open, json!([v]));
        e.sync();
        assert_eq!(
            e.l.etag(&mirror_key("o", "r")).unwrap(),
            Some(MIRROR_VERSION.to_string())
        );

        // Espelho anterior: issue sem `meta` e a versão antiga na marca,
        // com os ETags das listagens ainda válidos.
        let sem_meta = IssueRow {
            meta: Vec::new(),
            ..e.l.list_issues(e.project).unwrap()[0].clone()
        };
        e.l.apply_github(&GithubSnapshot {
            project_id: e.project,
            issues: vec![sem_meta],
            etags: vec![(mirror_key("o", "r"), (MIRROR_VERSION - 1).to_string())],
            synced_at: now(),
            ..GithubSnapshot::default()
        })
        .unwrap();
        assert!(e.l.list_issues(e.project).unwrap()[0].meta.is_empty());

        e.gh.clear_requests();
        let r = e.sync();
        assert_eq!(r.issues, 1);
        let reqs = e.gh.requests();
        assert!(
            reqs.iter()
                .filter(|(p, _)| *p == open || *p == closed)
                .all(|(_, inm)| inm.is_none()),
            "{reqs:?}"
        );
        assert_eq!(
            e.l.list_issues(e.project).unwrap()[0].meta,
            issue_row(&v).unwrap().meta
        );
        assert_eq!(
            e.l.etag(&mirror_key("o", "r")).unwrap(),
            Some(MIRROR_VERSION.to_string())
        );

        // Só uma vez: o ciclo seguinte volta aos ETags (tudo em 304).
        e.gh.clear_requests();
        assert_eq!(e.sync().issues, 0);
        assert!(e.gh.requests().iter().all(|(_, inm)| inm.is_some()));
    }

    fn open_pr(number: i64, work_item_id: i64, head: &str) -> PrRow {
        PrRow {
            number,
            work_item_id,
            head: head.into(),
            base: "develop".into(),
            state: PrState::Open,
            url: "u".into(),
            updated_at: 1,
            head_sha: None,
        }
    }

    /// Grava PRs no espelho como se uma rodada anterior os tivesse lido.
    fn seed_prs(e: &Env, prs: Vec<PrRow>) {
        e.l.apply_github(&GithubSnapshot {
            project_id: e.project,
            prs,
            synced_at: now(),
            ..GithubSnapshot::default()
        })
        .unwrap();
    }

    /// #349: o PR aberto no espelho é relido pelo número, seja qual for o
    /// work item: sem branch (7), concluído (8), aguardando o épico (9) ou
    /// com o PR aberto de outra branch, apagada depois (10). Quem está
    /// concluído sai da observação pela branch.
    #[test]
    fn pr_aberto_no_espelho_relido_pelo_numero() {
        let e = Env::new();
        let w: Vec<WorkItem> = (7..=10)
            .map(|n| {
                e.l.ensure_work_item(e.project, n, WorkItemKind::Issue)
                    .unwrap()
            })
            .collect();
        for (wi, b) in [
            (&w[1], "feat/8-x"),
            (&w[2], "feat/9-x"),
            (&w[3], "feat/10-x"),
        ] {
            e.l.set_work_item_branch(wi.id, b, "/wt").unwrap();
        }
        seed_prs(
            &e,
            vec![
                open_pr(70, w[0].id, "fix/sem-branch"),
                open_pr(80, w[1].id, "feat/8-x"),
                open_pr(90, w[2].id, "feat/9-x"),
                open_pr(100, w[3].id, "feat/10-antiga"),
            ],
        );
        e.l.set_work_item_status(w[1].id, WorkItemStatus::Concluido, "issue fechada")
            .unwrap();
        e.l.set_work_item_status(w[2].id, WorkItemStatus::AguardandoEpico, "teste")
            .unwrap();
        // A branch atual do 10 não lista o PR antigo.
        e.gh.set(&pulls_path("o", "r", "feat/10-x"), json!([]));

        let input = SyncInput::load(&e.l, e.project, now()).unwrap();
        let ws: Vec<i64> = input.work_items.iter().map(|w| w.gh_number).collect();
        assert_eq!(ws, vec![10]);
        let nums: Vec<i64> = input.open_prs.iter().map(|p| p.number).collect();
        assert_eq!(nums, vec![70, 80, 90, 100]);

        e.gh.set(
            &pull_path("o", "r", 70),
            gh_pr(70, "closed", true, "fix/sem-branch"),
        );
        e.gh.set(
            &pull_path("o", "r", 80),
            gh_pr(80, "closed", true, "feat/8-x"),
        );
        e.gh.set(
            &pull_path("o", "r", 90),
            gh_pr(90, "closed", false, "feat/9-x"),
        );
        e.gh.set(
            &pull_path("o", "r", 100),
            gh_pr(100, "closed", true, "feat/10-antiga"),
        );
        let r = e.sync();
        assert_eq!(r.prs, 4);
        assert!(e.l.open_prs(e.project).unwrap().is_empty());
        let state = |wi: &WorkItem| e.l.prs_for_work_item(wi.id).unwrap()[0].state;
        assert_eq!(
            w.iter().map(state).collect::<Vec<_>>(),
            vec![
                PrState::Merged,
                PrState::Merged,
                PrState::Closed,
                PrState::Merged
            ]
        );
        // O merge segue os gatilhos de sempre, com o `uid` do PR.
        assert!(r
            .status_changes
            .contains(&(w[0].id, WorkItemStatus::Concluido)));
        assert_eq!(
            e.l.list_events(w[0].id, 1).unwrap()[0].uid,
            "gh:pr:o/r#70:merged"
        );

        // Fora do espelho como abertos, não são mais relidos.
        e.gh.clear_requests();
        e.sync();
        assert!(e
            .gh
            .requests()
            .iter()
            .all(|(p, _)| !p.starts_with("/repos/o/r/pulls/")));
    }

    /// #349: o PR que a descoberta pela branch traz não é lido de novo pelo
    /// número (uma linha só, um evento só); com a listagem em `304`, a
    /// releitura pelo número vai com o ETag próprio e, em `304`, nada muda.
    #[test]
    fn descoberta_e_releitura_pelo_numero_sem_duplicar() {
        let e = Env::new();
        let wi =
            e.l.ensure_work_item(e.project, 2, WorkItemKind::Issue)
                .unwrap();
        e.l.set_work_item_branch(wi.id, "feat/2-x", "/wt").unwrap();
        let pulls = pulls_path("o", "r", "feat/2-x");
        let one = pull_path("o", "r", 30);
        e.gh.set(&pulls, json!([gh_pr(30, "open", false, "feat/2-x")]));
        e.gh.set(&one, gh_pr(30, "open", false, "feat/2-x"));
        e.sync();

        // A listagem muda: o PR vem nela e não é lido pelo número.
        e.gh.set(&pulls, json!([gh_pr(30, "closed", true, "feat/2-x")]));
        e.gh.set(&one, gh_pr(30, "closed", true, "feat/2-x"));
        e.gh.clear_requests();
        let r = e.sync();
        assert_eq!(r.prs, 1);
        assert_eq!(r.status_changes, vec![(wi.id, WorkItemStatus::Concluido)]);
        assert!(e.gh.requests().iter().all(|(p, _)| *p != one));
        let merged: Vec<_> =
            e.l.list_events(wi.id, 100)
                .unwrap()
                .into_iter()
                .filter(|ev| ev.uid == "gh:pr:o/r#30:merged")
                .collect();
        assert_eq!(merged.len(), 1);
    }

    /// #349: sem mudança no GitHub, a releitura pelo número só gasta o `304`
    /// (com o ETag da leitura anterior) e não grava nada.
    #[test]
    fn releitura_pelo_numero_em_304_nao_muda_nada() {
        let e = Env::new();
        let wi =
            e.l.ensure_work_item(e.project, 7, WorkItemKind::Issue)
                .unwrap();
        seed_prs(&e, vec![open_pr(70, wi.id, "feat/7-x")]);
        let one = pull_path("o", "r", 70);
        e.gh.set(&one, gh_pr(70, "open", false, "feat/7-x"));
        assert_eq!(e.sync().prs, 1);
        assert!(e.l.etag(&one).unwrap().is_some());

        e.gh.clear_requests();
        let r = e.sync();
        assert_eq!((r.prs, r.status_changes.len()), (0, 0));
        let reqs: Vec<_> =
            e.gh.requests()
                .into_iter()
                .filter(|(p, _)| *p == one)
                .collect();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].1.is_some());
        assert_eq!(e.l.open_prs(e.project).unwrap().len(), 1);
    }

    /// #349: o PR do espelho que responde `404` ou `410` pelo número fecha
    /// no espelho, sem gatilho, e a rodada segue; outro erro a cancela.
    #[test]
    fn pr_sumido_fecha_no_espelho() {
        for status in [404, 410] {
            let e = Env::new();
            let wi =
                e.l.ensure_work_item(e.project, 7, WorkItemKind::Issue)
                    .unwrap();
            seed_prs(&e, vec![open_pr(70, wi.id, "feat/7-x")]);
            e.gh.fail_next(&pull_path("o", "r", 70), status, &[]);
            let r = e.sync();
            assert!(r.status_changes.is_empty(), "{r:?}");
            assert!(e.l.open_prs(e.project).unwrap().is_empty());
            let pr = &e.l.prs_for_work_item(wi.id).unwrap()[0];
            assert_eq!((pr.number, pr.state), (70, PrState::Closed));
        }
        let e = Env::new();
        let wi =
            e.l.ensure_work_item(e.project, 7, WorkItemKind::Issue)
                .unwrap();
        seed_prs(&e, vec![open_pr(70, wi.id, "feat/7-x")]);
        e.gh.fail_next(&pull_path("o", "r", 70), 500, &[]);
        let input = SyncInput::load(&e.l, e.project, now()).unwrap();
        assert!(fetch(&e.api, &input).is_err());
    }

    /// Com erro na rodada, a versão não é gravada: o ciclo seguinte relê.
    #[test]
    fn versao_do_espelho_so_grava_com_a_rodada_inteira() {
        let e = Env::new();
        e.gh.set(
            &issues_path("o", "r", "open", None),
            json!([gh_issue(1, "open", None, 1)]),
        );
        let input = SyncInput::load(&e.l, e.project, now()).unwrap();
        assert!(input.mirror_stale);
        assert!(fetch(&e.api, &input).is_err());
        assert_eq!(e.l.etag(&mirror_key("o", "r")).unwrap(), None);
        e.gh.set(&sub_issues_path("o", "r", 1), json!([]));
        e.sync();
        assert!(
            !SyncInput::load(&e.l, e.project, now())
                .unwrap()
                .mirror_stale
        );
    }

    fn numeros(l: &Ledger, project: i64) -> Vec<(i64, Option<i64>)> {
        l.list_issues(project)
            .unwrap()
            .iter()
            .map(|i| (i.gh_number, i.parent_number))
            .collect()
    }

    /// #89: o épico 1 do espelho foi apagado (ou transferido) com as filhas 2
    /// e 3; a 4 saiu do épico e segue nas listagens. As `sub_issues` do 1
    /// respondem `status`: a rodada termina, grava o snapshot e tira do
    /// espelho o épico e as filhas que sumiram; os work items concluem.
    fn epico_apagado_sai_do_espelho(status: u16) {
        let e = Env::new();
        let open = issues_path("o", "r", "open", None);
        let subs = sub_issues_path("o", "r", 1);
        let w1 =
            e.l.ensure_work_item(e.project, 1, WorkItemKind::Epic)
                .unwrap();
        let w2 =
            e.l.ensure_work_item(e.project, 2, WorkItemKind::Issue)
                .unwrap();
        let w5 =
            e.l.ensure_work_item(e.project, 5, WorkItemKind::Issue)
                .unwrap();
        e.gh.set(
            &open,
            json!([
                gh_issue(1, "open", None, 3),
                gh_issue(2, "open", Some(1), 0),
                gh_issue(5, "open", None, 0)
            ]),
        );
        e.gh.set(
            &subs,
            json!([
                gh_issue(2, "open", Some(1), 0),
                gh_issue(3, "closed", Some(1), 0),
                gh_issue(4, "open", Some(1), 0)
            ]),
        );
        e.sync();
        assert_eq!(
            numeros(&e.l, e.project),
            vec![
                (1, None),
                (2, Some(1)),
                (3, Some(1)),
                (4, Some(1)),
                (5, None)
            ]
        );

        e.gh.set(
            &open,
            json!([gh_issue(4, "open", None, 0), gh_issue(5, "open", None, 0)]),
        );
        e.gh.fail_next(&subs, status, &[]);
        let r = e.sync();
        let gone = |n, epic| GoneIssue {
            gh_number: n,
            status,
            epic,
        };
        assert_eq!(
            r.removed,
            vec![gone(1, None), gone(2, Some(1)), gone(3, Some(1))]
        );
        assert_eq!(numeros(&e.l, e.project), vec![(4, None), (5, None)]);
        assert_eq!(
            r.removed[0].to_string(),
            format!("issue #1 não existe mais no GitHub ({status})")
        );
        // Snapshot gravado: sync em dia e ETags da rodada.
        let st = e.l.sync_state(e.project).unwrap().unwrap();
        assert_eq!((st.last_ok_at, st.last_error), (Some(now()), None));
        assert!(e.l.etag(&open).unwrap().is_some());
        assert_eq!(
            r.status_changes,
            vec![
                (w1.id, WorkItemStatus::Concluido),
                (w2.id, WorkItemStatus::Concluido)
            ]
        );
        let ev = &e.l.list_events(w2.id, 1).unwrap()[0];
        assert_eq!(ev.uid, "gh:issue:o/r#2:gone");
        assert_eq!(ev.payload["cause"], "issue_gone");
        assert_eq!(
            ev.payload["reason"],
            "issue apagada ou transferida no GitHub"
        );
        assert_eq!(
            e.l.get_work_item(w5.id).unwrap().status,
            WorkItemStatus::Backlog
        );

        // Fora do espelho, o épico deixa de ser consultado.
        e.gh.clear_requests();
        e.sync();
        assert!(e.gh.requests().iter().all(|(p, _)| *p != subs));
    }

    #[test]
    fn epico_apagado_410_sai_do_espelho() {
        epico_apagado_sai_do_espelho(410);
    }

    #[test]
    fn epico_transferido_404_sai_do_espelho() {
        epico_apagado_sai_do_espelho(404);
    }

    /// Com as listagens em `304`, não dá para saber se uma filha do épico
    /// apagado ainda existe: elas são relidas sem ETag, e só sai a filha
    /// que não aparece nelas.
    #[test]
    fn epico_apagado_com_listagens_em_304_rele_as_listagens() {
        let e = Env::new();
        let open = issues_path("o", "r", "open", None);
        let subs = sub_issues_path("o", "r", 1);
        // O épico 1 e a filha 2 só estão no espelho; a filha 4 é listada.
        e.l.apply_github(&GithubSnapshot {
            project_id: e.project,
            issues: vec![
                issue_row(&gh_issue(1, "open", None, 2)).unwrap(),
                issue_row(&gh_issue(2, "open", Some(1), 0)).unwrap(),
            ],
            synced_at: now(),
            ..GithubSnapshot::default()
        })
        .unwrap();
        e.gh.set(&open, json!([gh_issue(4, "open", Some(1), 0)]));
        e.gh.set(
            &subs,
            json!([
                gh_issue(2, "open", Some(1), 0),
                gh_issue(4, "open", Some(1), 0)
            ]),
        );
        e.sync();
        assert_eq!(
            numeros(&e.l, e.project),
            vec![(1, None), (2, Some(1)), (4, Some(1))]
        );

        e.gh.fail_next(&subs, 410, &[]);
        e.gh.clear_requests();
        let r = e.sync();
        let nums: Vec<i64> = r.removed.iter().map(|g| g.gh_number).collect();
        assert_eq!(nums, vec![1, 2]);
        assert_eq!(numeros(&e.l, e.project), vec![(4, Some(1))]);
        let reqs: Vec<_> =
            e.gh.requests()
                .into_iter()
                .filter(|(p, _)| *p == open)
                .collect();
        assert_eq!(reqs.len(), 2, "{reqs:?}");
        assert!(reqs[0].1.is_some() && reqs[1].1.is_none(), "{reqs:?}");
    }

    /// Outro status nas `sub_issues` de um épico do espelho (aqui `500`)
    /// continua cancelando a rodada, sem snapshot.
    #[test]
    fn erro_500_nas_sub_issues_do_epico_do_espelho_cancela_a_rodada() {
        let e = Env::new();
        let open = issues_path("o", "r", "open", None);
        let subs = sub_issues_path("o", "r", 1);
        e.gh.set(&open, json!([gh_issue(1, "open", None, 1)]));
        e.gh.set(&subs, json!([gh_issue(2, "open", Some(1), 0)]));
        e.sync();
        let antes = numeros(&e.l, e.project);
        let etag = e.l.etag(&open).unwrap();

        e.gh.set(&open, json!([]));
        e.gh.fail_next(&subs, 500, &[]);
        let input = SyncInput::load(&e.l, e.project, now()).unwrap();
        let err = fetch(&e.api, &input).unwrap_err();
        assert!(matches!(err, GhError::Http { status: 500, .. }), "{err}");
        assert_eq!(numeros(&e.l, e.project), antes);
        assert_eq!(e.l.etag(&open).unwrap(), etag);
    }

    /// O `404` nas `sub_issues` de um épico que não veio do espelho, só das
    /// listagens desta rodada, não é de issue apagada: cancela a rodada.
    #[test]
    fn erro_numa_consulta_nao_gera_snapshot() {
        let e = Env::new();
        e.gh.set(
            &issues_path("o", "r", "open", None),
            json!([gh_issue(1, "open", None, 1)]),
        );
        // sub_issues do épico não publicado → 404.
        let input = SyncInput::load(&e.l, e.project, now()).unwrap();
        let err = fetch(&e.api, &input).unwrap_err();
        assert!(matches!(err, GhError::Http { status: 404, .. }), "{err}");
        assert!(e.l.list_issues(e.project).unwrap().is_empty());
        assert_eq!(
            e.l.etag(&issues_path("o", "r", "open", None)).unwrap(),
            None
        );
    }

    // --- Checks do head do PR (#129) ---

    fn check_run(id: i64, name: &str, status: &str, conclusion: Option<&str>) -> Value {
        json!({
            "id": id, "name": name, "status": status, "conclusion": conclusion,
            "html_url": format!("https://github.com/o/r/runs/{id}"),
            "details_url": format!("https://github.com/o/r/actions/runs/77/job/{id}"),
            "external_id": "", "app": { "slug": "github-actions" },
        })
    }

    /// Work item #2 com o PR 30 aberto (`sha-30`) e os checks publicados.
    fn env_com_pr_aberto(runs: Value, statuses: Value) -> (Env, i64) {
        let e = Env::new();
        let wi =
            e.l.ensure_work_item(e.project, 2, WorkItemKind::Issue)
                .unwrap();
        e.l.set_work_item_branch(wi.id, "feat/2-x", "/wt/feat__2-x")
            .unwrap();
        e.gh.set(
            &issues_path("o", "r", "open", None),
            json!([gh_issue(2, "open", None, 0)]),
        );
        e.gh.set(
            &pulls_path("o", "r", "feat/2-x"),
            json!([gh_pr(30, "open", false, "feat/2-x")]),
        );
        // A releitura pelo número (#349), quando a listagem vem em `304`.
        e.gh.set(
            &pull_path("o", "r", 30),
            gh_pr(30, "open", false, "feat/2-x"),
        );
        e.gh.set(
            &check_runs_path("o", "r", "sha-30"),
            json!({ "total_count": 9, "check_runs": runs }),
        );
        e.gh.set(
            &commit_status_path("o", "r", "sha-30"),
            json!({ "state": "pending", "statuses": statuses }),
        );
        (e, wi.id)
    }

    /// Requisições aos checks do commit (check runs e status).
    fn check_requests(gh: &FakeGitHub) -> Vec<(String, Option<String>)> {
        gh.requests()
            .into_iter()
            .filter(|(p, _)| p.contains("/commits/"))
            .collect()
    }

    #[test]
    fn caminhos_dos_checks() {
        assert_eq!(
            check_runs_path("acme", "acme-web", "abc123"),
            "/repos/acme/acme-web/commits/abc123/check-runs?per_page=100"
        );
        assert_eq!(
            commit_status_path("acme", "acme-web", "abc123"),
            "/repos/acme/acme-web/commits/abc123/status?per_page=100"
        );
        assert_eq!(
            job_logs_path("acme", "acme-web", 456),
            "/repos/acme/acme-web/actions/jobs/456/logs"
        );
    }

    #[test]
    fn job_id_do_actions() {
        let c = |v: Value| actions_job_id(&v);
        assert_eq!(
            c(json!({ "details_url": "https://github.com/acme/acme-web/actions/runs/1/job/456" })),
            Some(456)
        );
        assert_eq!(
            c(
                json!({ "details_url": "https://github.com/acme/acme-web/actions/runs/1/jobs/457?pr=3" })
            ),
            Some(457)
        );
        // Fora do Actions: o `external_id` numérico, senão nada.
        assert_eq!(
            c(json!({ "details_url": "https://ci.example.com/build/9", "external_id": "88" })),
            Some(88)
        );
        assert_eq!(
            c(
                json!({ "details_url": "https://ci.example.com/build/9", "external_id": "x-1", "id": 5 })
            ),
            None
        );
        // Check run do app `github-actions` sem `details_url`: o `id` é o do job.
        assert_eq!(
            c(json!({ "id": 12, "app": { "slug": "github-actions" } })),
            Some(12)
        );
    }

    /// Critério de aceite: um PR fictício com um check falho aparece com a
    /// falha e o nome do job, por PR e por work item, e no resumo da árvore.
    #[test]
    fn pr_com_check_falho_aparece_com_a_falha_e_o_job() {
        let (e, wi) = env_com_pr_aberto(
            json!([
                check_run(456, "build", "completed", Some("success")),
                check_run(457, "test", "completed", Some("failure")),
            ]),
            json!([{
                "context": "ci/lint", "state": "success",
                "target_url": "https://ci.example.com/lint/1",
            }]),
        );
        e.sync();
        let c = e.l.pr_checks(e.project, 30).unwrap().unwrap();
        assert_eq!(
            (c.head_sha.as_str(), c.state),
            ("sha-30", ChecksState::Failure)
        );
        assert_eq!((c.head.as_str(), c.base.as_str()), ("feat/2-x", "develop"));
        let failed: Vec<_> = c.failed().collect();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].name, "test");
        assert_eq!(failed[0].conclusion.as_deref(), Some("failure"));
        assert_eq!(failed[0].job_id, Some(457));
        assert_eq!(
            failed[0].url.as_deref(),
            Some("https://github.com/o/r/runs/457")
        );
        let lint = c.checks.iter().find(|c| c.name == "ci/lint").unwrap();
        assert_eq!(
            (lint.source, lint.job_id),
            (ct_ledger::CheckSource::Status, None)
        );
        assert_eq!(c.summary().text, "3 checks, 1 falhou");
        assert_eq!(e.l.pr_checks_for_work_item(wi).unwrap(), vec![c]);
        // O resumo vai junto do PR na árvore do projeto.
        let tree = e.l.project_tree(e.project).unwrap();
        let summary = tree.roots[0].summary.pr_checks.as_ref().unwrap();
        assert_eq!((summary.total, summary.failed), (3, 1));
        assert_eq!(summary.text, "3 checks, 1 falhou");
    }

    /// Critério de aceite: sem mudança de SHA nem de checks, o ciclo só gasta
    /// o `304` (com o ETag da leitura anterior do mesmo SHA); com tudo
    /// concluído, nem isso.
    #[test]
    fn sem_mudanca_os_checks_so_gastam_o_304() {
        let (e, _) = env_com_pr_aberto(
            json!([check_run(456, "build", "in_progress", None)]),
            json!([]),
        );
        e.sync();
        let c = e.l.pr_checks(e.project, 30).unwrap().unwrap();
        assert_eq!(c.state, ChecksState::Pending);
        assert_eq!(c.summary().text, "1 check, 1 em andamento");

        e.gh.clear_requests();
        e.sync();
        let reqs = check_requests(&e.gh);
        assert_eq!(reqs.len(), 2, "{reqs:?}");
        assert!(reqs.iter().all(|(_, inm)| inm.is_some()), "{reqs:?}");
        assert_eq!(e.l.pr_checks(e.project, 30).unwrap().unwrap(), c);

        // O check conclui: a leitura muda e grava.
        e.gh.set(
            &check_runs_path("o", "r", "sha-30"),
            json!({ "total_count": 1, "check_runs": [
                check_run(456, "build", "completed", Some("success")),
            ]}),
        );
        e.gh.clear_requests();
        e.sync();
        assert_eq!(check_requests(&e.gh).len(), 2);
        let c = e.l.pr_checks(e.project, 30).unwrap().unwrap();
        assert_eq!(
            (c.state, c.summary().text.as_str()),
            (ChecksState::Success, "1 check, passou")
        );

        // Mesmo SHA, tudo concluído: os checks não são relidos.
        e.gh.clear_requests();
        e.sync();
        assert!(check_requests(&e.gh).is_empty());
    }

    /// Head novo: os checks do SHA antigo dão lugar aos do novo, lidos sem
    /// ETag; PR mesclado sai do espelho dos checks.
    #[test]
    fn sha_novo_rele_e_pr_fechado_sai() {
        let (e, _) = env_com_pr_aberto(
            json!([check_run(456, "build", "completed", Some("failure"))]),
            json!([]),
        );
        e.sync();
        assert_eq!(
            e.l.pr_checks(e.project, 30).unwrap().unwrap().state,
            ChecksState::Failure
        );

        let mut pr = gh_pr(30, "open", false, "feat/2-x");
        pr["head"]["sha"] = json!("sha-31");
        e.gh.set(&pulls_path("o", "r", "feat/2-x"), json!([pr]));
        e.gh.set(
            &check_runs_path("o", "r", "sha-31"),
            json!({ "total_count": 1, "check_runs": [
                check_run(458, "build", "queued", None),
            ]}),
        );
        e.gh.set(
            &commit_status_path("o", "r", "sha-31"),
            json!({ "state": "pending", "statuses": [] }),
        );
        e.gh.clear_requests();
        e.sync();
        let reqs = check_requests(&e.gh);
        assert_eq!(reqs.len(), 2, "{reqs:?}");
        assert!(reqs
            .iter()
            .all(|(p, inm)| p.contains("sha-31") && inm.is_none()));
        let c = e.l.pr_checks(e.project, 30).unwrap().unwrap();
        assert_eq!(
            (c.head_sha.as_str(), c.state),
            ("sha-31", ChecksState::Pending)
        );
        assert_eq!(c.checks.len(), 1);
        assert_eq!(c.checks[0].job_id, Some(458));

        let mut pr = gh_pr(30, "closed", true, "feat/2-x");
        pr["head"]["sha"] = json!("sha-31");
        e.gh.set(&pulls_path("o", "r", "feat/2-x"), json!([pr]));
        e.sync();
        assert_eq!(e.l.pr_checks(e.project, 30).unwrap(), None);
        assert!(e.l.list_pr_checks(e.project).unwrap().is_empty());
    }

    /// Um erro HTTP nos checks de um PR (ex.: token sem permissão) não
    /// derruba a rodada: o resto do espelho é aplicado e os checks ficam
    /// para o próximo ciclo.
    #[test]
    fn erro_nos_checks_nao_derruba_a_rodada() {
        let (e, wi) = env_com_pr_aberto(json!([]), json!([]));
        e.gh.fail_next(&check_runs_path("o", "r", "sha-30"), 403, &[]);
        let applied = e.sync();
        assert_eq!(
            applied.status_changes,
            vec![(wi, WorkItemStatus::EmRevisao)]
        );
        assert_eq!(e.l.pr_checks(e.project, 30).unwrap(), None);
        // Próximo ciclo lê; sem checks, fica pendente ("sem checks").
        e.sync();
        let c = e.l.pr_checks(e.project, 30).unwrap().unwrap();
        assert_eq!(
            (c.state, c.summary().text.as_str()),
            (ChecksState::Pending, "sem checks")
        );
    }
}
