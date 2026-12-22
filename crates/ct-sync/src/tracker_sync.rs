//! Sync do projeto Jira (+ GitLab) no ambiente (spec do Jira e GitLab §5.2,
//! §6, issue #349): roda o comando de credencial uma vez por ciclo, confere
//! a prontidão do jira-cli, busca no Jira sem o lock do ledger e aplica com
//! `apply_github`, como o `GithubSync` faz com o GitHub.
//!
//! A listagem (`issue list --raw`) só traz chave e `updated` confiáveis: a
//! issue nova ou com `updated` diferente do cache é lida com `issue view
//! --raw`, que tem a categoria do status e os campos do épico. O recorte é
//! incremental (`updated >= -<m>m`), com reconciliação diária e no primeiro
//! ciclo (abertas e fechadas nos últimos 30 dias). A marca da última
//! reconciliação fica no `gh_etag` (`jira:full:<owner>/<repo>`), com a
//! configuração que a gerou: mudar `type_map`, os campos do épico ou o da
//! sprint força uma reconciliação que relê todas as issues; subir o
//! `MIRROR_VERSION` (o que a leitura extrai mudou, como as sprints) também,
//! uma vez. Mudar o `jql` força a reconciliação sem reler o que não mudou.
//!
//! O JQL define o conjunto espelhado: na reconciliação de um projeto com
//! JQL, a listagem do JQL puro diz o que ficou de fora, e isso sai do
//! espelho (no ambiente e, pelo `issue_mirror` com `removed`, no hub), menos
//! as issues com work item e os ancestrais delas, que ficam em
//! `jira:pinned:<owner>/<repo>` e são lidas pela chave em todo ciclo. Sem
//! poda com a listagem falhando ou vazia, ou, com o JQL igual ao do último
//! ciclo, tirando mais da metade do espelho.
//!
//! As issues lidas são gravadas em lotes (`batch_size`, 200), cada um numa
//! transação (`apply_tracker_batch`), com o progresso no log e na prontidão
//! (`progress`, que sobe ao hub no `tracker_status`). O cursor incremental
//! (`last_ok_at`) e a marca da reconciliação só avançam no `apply_github` do
//! fim: um ciclo interrompido deixa os lotes gravados, e o próximo recomeça
//! do mesmo recorte, pulando o que já está no cache com o mesmo `updated`.
//! A falha de leitura de uma issue não derruba o ciclo: a chave vai para
//! `jira:retry:<owner>/<repo>` no `gh_etag` (lida de novo no próximo ciclo)
//! e o ciclo termina com aviso no `last_error`. Senha recusada, jira-cli
//! sumido ou `MAX_FAILS_IN_A_ROW` falhas seguidas (Jira fora do ar) derrubam
//! o ciclo.
//!
//! No mesmo ciclo, o GitLab (#350): o comando de credencial do GitLab, a
//! prontidão do glab (`glab version`, `glab api version`) e os MRs da branch
//! de cada work item em andamento (`glab mr list -s <branch>`), que entram
//! no `GithubSnapshot.prs` como os PRs do GitHub: o MR mesclado ou fechado dá
//! o mesmo gatilho de status, o mesmo evento e a mesma conclusão do PR.
//! Dos MRs abertos, também o pipeline do head (os jobs viram checks) e as
//! discussões não resolvidas, como os checks e as threads do GitHub
//! (#134): o pipeline enquanto o SHA for novo ou não tiver concluído, as
//! discussões quando o `updated_at` do MR muda.
//!
//! O rastreador também pode ser o GitLab (épico #460, issue #463), no
//! mesmo GitLab da forja: o ciclo separa o lado do rastreador (Jira ou
//! GitLab: prontidão e leitura das issues, [`crate::gitlab_tracker`]) do
//! lado da forja GitLab (os MRs, que não mudam). As peças do ciclo valem
//! para os dois rastreadores: a agenda da reconciliação ([`schedule`]), a
//! leitura item a item com as falhas seguidas ([`read_all`]), os lotes
//! ([`link_batch`]) e a poda com as issues fixadas ([`prune_plan`]). As
//! marcas no `gh_etag` levam o tipo do rastreador (`gitlab:full:…`).
//!
//! No ambiente de sync do projeto (`sync_role`), as issues e os MRs que
//! mudaram sobem como `issue_mirror` e `pr_mirror` (dentro do
//! `apply_github`) e o fim de cada ciclo, com ou sem erro, como
//! `tracker_status`.

use crate::github::ProjectSync;
use crate::gitlab::{project_path, GitlabRemote};
use ct_core::provider::{CredentialSource, ProviderKind};
use ct_core::{
    now_ms, GitlabConfig, GitlabReadiness, GitlabTrackerConfig, JiraConfig, JiraReadiness, PrState,
    ResolvedConnections, TrackerConfig, TrackerIssueAdded, TrackerKind, TrackerProgress,
    TrackerReadiness, WorkItemStatus,
};
use ct_gitlab::{mr_row, Associations, Glab};
use ct_jira::{
    issue_row, list_entry, server_version, JiraCli, JiraError, ListEvent, ListQuery, Secret,
    CREDENTIAL_DEADLINE, DEADLINE, LIST_DEADLINE, LIST_RETRY_WAITS, PAGE_SIZE,
};
use ct_ledger::{
    project_key, ChecksRead, GithubSnapshot, IssueRow, Ledger, PrChecks, PrChecksFetch,
    PrChecksSnapshot, PrReviews, PrRow, Project, ReviewTarget,
};
use ct_sessions::resolver::{gitlab_key, jira_key, Ask, CredentialResolver};
use ct_sessions::{Result, SessionsError, SyncHandle};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Intervalo entre reconciliações completas.
pub(crate) const FULL_EVERY_MS: i64 = 24 * 3_600_000;
/// Folga do recorte incremental, em minutos, além do tempo desde o último
/// sucesso.
pub(crate) const INCREMENTAL_SLACK_MIN: i64 = 5;
/// `issue view` em paralelo (o primeiro ciclo lê todas as issues).
const VIEW_WORKERS: usize = 4;
/// Issues lidas por lote: cada lote vai ao ledger (e ao hub) quando
/// termina, para o primeiro ciclo não deixar o projeto vazio até o fim.
pub const BATCH_SIZE: usize = 200;
/// Intervalo mínimo entre os `tracker_status` de progresso no outbox.
const PROGRESS_EVERY_MS: i64 = 30_000;
/// `issue view` falhando em seguida que derrubam o ciclo (Jira fora do ar).
const MAX_FAILS_IN_A_ROW: usize = 10;
/// Chaves citadas no aviso das issues não lidas.
const FAILED_SHOWN: usize = 5;
/// Páginas da listagem entre um log de progresso e outro.
const LIST_LOG_EVERY_PAGES: usize = 5;

/// Binários e prazos do jira-cli e do glab.
#[derive(Debug, Clone)]
pub struct TrackerSyncConfig {
    /// `jira_bin` do `config.toml` (padrão `"jira"`).
    pub jira_bin: String,
    /// `glab_bin` do `config.toml` (padrão `"glab"`).
    pub glab_bin: String,
    /// Prazo de cada chamada ao jira-cli fora a listagem (`issue view`,
    /// `me`, `serverinfo`); `jira_view_timeout_secs` do `config.toml`.
    pub view_deadline: Duration,
    /// Prazo de cada página do `issue list`; `jira_list_timeout_secs` do
    /// `config.toml`.
    pub list_deadline: Duration,
    /// Esperas antes de pedir de novo uma página da listagem que falhou por
    /// prazo ou erro transitório (uma tentativa a mais por item).
    pub list_retry_waits: Vec<Duration>,
    /// Prazo de cada chamada ao glab.
    pub glab_deadline: Duration,
    /// Prazo do comando de credencial.
    pub credential_deadline: Duration,
    /// Issues por lote gravado (`BATCH_SIZE`).
    pub batch_size: usize,
}

impl TrackerSyncConfig {
    pub fn new(jira_bin: &str) -> Self {
        TrackerSyncConfig {
            jira_bin: jira_bin.to_string(),
            glab_bin: "glab".to_string(),
            view_deadline: DEADLINE,
            list_deadline: LIST_DEADLINE,
            list_retry_waits: LIST_RETRY_WAITS.to_vec(),
            glab_deadline: ct_gitlab::DEADLINE,
            credential_deadline: CREDENTIAL_DEADLINE,
            batch_size: BATCH_SIZE,
        }
    }

    /// Prazos do jira-cli: `view` para o `issue view` e as conferências,
    /// `list` para cada página do `issue list`.
    pub fn with_jira_deadlines(mut self, view: Duration, list: Duration) -> Self {
        self.view_deadline = view;
        self.list_deadline = list;
        self
    }

    pub fn with_glab_bin(mut self, glab_bin: &str) -> Self {
        self.glab_bin = glab_bin.to_string();
        self
    }

    /// O glab com os mesmos prazos, para a limpeza das branches remotas.
    pub fn gitlab(&self) -> GitlabRemote {
        GitlabRemote {
            glab_bin: self.glab_bin.clone(),
            cli_deadline: self.glab_deadline,
            credential_deadline: self.credential_deadline,
            credentials: Default::default(),
            env_cache: None,
            resolver: Arc::new(CredentialResolver::new()),
        }
    }
}

/// Chave `<rastreador>:<what>:<owner>/<repo>` no `gh_etag` (`full`, a
/// marca da reconciliação; `retry`, as issues a ler de novo; `pinned`, as
/// fixadas fora do filtro).
pub(crate) fn mark_key(tracker: TrackerKind, what: &str, owner: &str, repo: &str) -> String {
    format!("{tracker}:{what}:{}", project_key(owner, repo))
}

/// Chave da marca da última reconciliação no `gh_etag`.
pub fn full_mark_key(owner: &str, repo: &str) -> String {
    mark_key(TrackerKind::Jira, "full", owner, repo)
}

/// Chave, no `gh_etag`, das issues que o último ciclo concluído não
/// conseguiu ler (separadas por espaço): o ciclo seguinte lê de novo.
pub fn retry_key(owner: &str, repo: &str) -> String {
    mark_key(TrackerKind::Jira, "retry", owner, repo)
}

/// Versão do que a leitura extrai de cada issue. Subir o número faz a
/// marca da última reconciliação deixar de bater e o próximo ciclo reler o
/// projeto uma vez (como mudar a configuração): 2 = com as sprints; 3 = com
/// os metadados (`meta`); 4 = com os responsáveis (`assignees`, #149); 5 =
/// com o hash da descrição (`body_hash`, #397).
pub const MIRROR_VERSION: i64 = 5;

/// Chave, no `gh_etag`, das issues fora do JQL que ficam no espelho por
/// ter work item (separadas por espaço): cada ciclo as lê pela chave, como
/// as de `retry_key`, porque a listagem com o JQL não as traz.
pub fn pinned_key(owner: &str, repo: &str) -> String {
    mark_key(TrackerKind::Jira, "pinned", owner, repo)
}

/// Fração do espelho acima da qual a poda, com o JQL igual ao do último
/// ciclo, é tida como erro (listagem incompleta) e não acontece.
const PRUNE_MAX_SHARE: f64 = 0.5;

/// O que muda o resultado da leitura de cada issue: com outro valor, a
/// reconciliação relê todas as issues listadas. O JQL fica de fora: ele
/// muda o conjunto espelhado, não o que se lê de cada issue.
///
/// Os campos do projeto (`extra_fields`, ID e rótulo) só entram quando há
/// algum: a marca do projeto sem eles fica igual à de antes. `url` é a URL
/// da conexão do Jira (#277): a mesma de antes, quando o pull a copiava para
/// o cadastro, então a marca gravada não muda.
fn read_fingerprint(c: &JiraConfig, url: &str) -> serde_json::Value {
    let mut v = json!({
        "mirror": MIRROR_VERSION,
        "project_key": c.project_key,
        "type_map": c.type_map,
        "epic_link_field": c.epic_link_field,
        "epic_name_field": c.epic_name_field,
        "sprint_field": c.sprint_field.trim(),
        "url": url,
    });
    if !c.extra_fields.is_empty() {
        v["extra_fields"] = c
            .extra_fields
            .iter()
            .map(|f| json!([f.id.trim(), f.label.trim()]))
            .collect();
    }
    v
}

/// Chaves da marca que dizem o conjunto espelhado (o filtro), não o que se
/// lê de cada issue.
const FILTER_KEYS: [&str; 3] = ["jql", "active_sprint_only", "max_issues"];

/// O filtro do espelho: o JQL efetivo, o modo e o limite.
fn filter_fingerprint(c: &JiraConfig) -> [serde_json::Value; 3] {
    [
        c.effective_jql().into(),
        c.active_sprint_only.into(),
        c.issue_limit().into(),
    ]
}

/// A configuração da marca da reconciliação: a da leitura mais o filtro.
/// Com outro valor, o ciclo é uma reconciliação.
#[cfg(test)]
fn fingerprint(c: &JiraConfig, url: &str) -> String {
    merged_fingerprint(
        read_fingerprint(c, url),
        &FILTER_KEYS,
        &filter_fingerprint(c),
    )
}

/// A marca da leitura (`read`) com as chaves do filtro.
pub(crate) fn merged_fingerprint(
    mut read: serde_json::Value,
    keys: &[&str],
    filter: &[serde_json::Value],
) -> String {
    for (k, f) in keys.iter().zip(filter) {
        read[*k] = f.clone();
    }
    read.to_string()
}

/// O que a marca da última reconciliação diz do ciclo de agora, para
/// qualquer rastreador: a marca da leitura (`read`) e o filtro (`keys` e
/// `filter`, na mesma ordem).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Schedule {
    /// Reconciliação: primeiro ciclo, configuração mudada ou 24 h desde a
    /// última.
    pub full: bool,
    /// Relê todas as issues listadas (a configuração da leitura mudou).
    pub reread_all: bool,
    /// Nova marca, gravada só com o sucesso do ciclo (só na reconciliação).
    pub mark: Option<String>,
    /// O filtro mudou desde a última reconciliação (a poda grande é
    /// esperada).
    pub filter_changed: bool,
}

pub(crate) fn schedule(
    read: serde_json::Value,
    keys: &[&str],
    filter: &[serde_json::Value],
    input: &TrackerInput,
    now: i64,
) -> Schedule {
    let fp = merged_fingerprint(read.clone(), keys, filter);
    // A marca de antes, em JSON; a de antes das sprints não tem `mirror` e
    // a ilegível conta como outra configuração.
    let old: Option<serde_json::Value> = input
        .mark
        .as_ref()
        .and_then(|(_, f)| serde_json::from_str(f).ok());
    let reread_all = input.mark.is_some()
        && old
            .as_ref()
            .map(|o| {
                let mut o = o.clone();
                if let Some(m) = o.as_object_mut() {
                    for k in keys {
                        m.remove(*k);
                    }
                }
                o
            })
            .as_ref()
            != Some(&read);
    // A marca anterior a uma chave do filtro não a tem: conta como filtro
    // mudado (a primeira poda pelo limite é esperada).
    let filter_changed = input.mark.is_some()
        && old
            .as_ref()
            .map(|o| keys.iter().map(|k| o.get(*k).cloned()).collect::<Vec<_>>())
            != Some(filter.iter().cloned().map(Some).collect());
    let full = match (&input.mark, input.last_ok_at) {
        (Some((at, f)), Some(_)) => *f != fp || now - at >= FULL_EVERY_MS,
        _ => true,
    };
    if !full {
        return Schedule {
            full,
            reread_all: false,
            mark: None,
            filter_changed: false,
        };
    }
    Schedule {
        full,
        reread_all,
        mark: Some(format!("{now} {fp}")),
        filter_changed,
    }
}

/// O que a busca precisa do ledger, lido de uma vez (lock curto).
pub(crate) struct TrackerInput {
    pub(crate) cached: HashMap<i64, IssueRow>,
    /// `(quando, configuração)` da última reconciliação.
    pub(crate) mark: Option<(i64, String)>,
    pub(crate) last_ok_at: Option<i64>,
    /// Chaves que o último ciclo concluído não leu (`retry_key`; no GitLab,
    /// os números).
    pub(crate) retry: Vec<String>,
    /// Chaves fora do filtro mantidas por ter work item (`pinned_key`; no
    /// GitLab, os números).
    pub(crate) pinned: Vec<String>,
    /// Números das issues com work item (qualquer status) neste ambiente.
    pub(crate) work_items: HashSet<i64>,
    /// `(work item, branch)` cujos MRs o ciclo lê: com branch registrada,
    /// não concluído e com o último MR do espelho não mesclado.
    watched: Vec<(i64, String)>,
    /// Checks do espelho por MR (#134): o SHA igual com tudo concluído não
    /// é relido.
    checks: HashMap<i64, PrChecks>,
}

impl TrackerInput {
    /// Sem nada (testes do recorte).
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        TrackerInput {
            cached: HashMap::new(),
            mark: None,
            last_ok_at: None,
            retry: Vec::new(),
            pinned: Vec::new(),
            work_items: HashSet::new(),
            watched: Vec::new(),
            checks: HashMap::new(),
        }
    }

    /// As marcas do `gh_etag` são as do rastreador do projeto
    /// ([`mark_key`]).
    pub(crate) fn load(l: &Ledger, project: &Project) -> ct_ledger::Result<Self> {
        let kind = project.tracker.kind();
        let key = |what: &str| mark_key(kind, what, &project.gh_owner, &project.gh_repo);
        let mark = l.etag(&key("full"))?.and_then(|m| {
            let (at, fp) = m.split_once(' ')?;
            Some((at.parse().ok()?, fp.to_string()))
        });
        Ok(TrackerInput {
            cached: l
                .list_issues(project.id)?
                .into_iter()
                .map(|i| (i.gh_number, i))
                .collect(),
            mark,
            last_ok_at: l.sync_state(project.id)?.and_then(|s| s.last_ok_at),
            retry: l
                .etag(&key("retry"))?
                .map(|r| r.split_whitespace().map(String::from).collect())
                .unwrap_or_default(),
            pinned: l
                .etag(&key("pinned"))?
                .map(|r| r.split_whitespace().map(String::from).collect())
                .unwrap_or_default(),
            work_items: l
                .list_work_items(project.id)?
                .iter()
                .map(|w| w.gh_number)
                .collect(),
            watched: watched_branches(l, project.id)?,
            checks: l
                .list_pr_checks(project.id)?
                .into_iter()
                .map(|c| (c.pr_number, c))
                .collect(),
        })
    }
}

/// Work items cujos MRs o ciclo lê (spec §7.2), como os PRs do `GithubSync`:
/// com branch registrada e não concluídos, sem o que já tem o último MR
/// mesclado.
fn watched_branches(l: &Ledger, project_id: i64) -> ct_ledger::Result<Vec<(i64, String)>> {
    let mut out = Vec::new();
    for w in l.list_work_items(project_id)? {
        let Some(branch) = w.branch.filter(|b| !b.trim().is_empty()) else {
            continue;
        };
        if w.status == WorkItemStatus::Concluido {
            continue;
        }
        let last = l.prs_for_work_item(w.id)?.into_iter().next();
        if last.is_some_and(|p| p.state == PrState::Merged) {
            continue;
        }
        out.push((w.id, branch));
    }
    Ok(out)
}

/// Recorte de um ciclo.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    /// Filtro do `-q` (o jira-cli acrescenta o `project = ...`).
    jql: String,
    /// Relê todas as issues listadas (a configuração mudou).
    reread_all: bool,
    /// Nova marca da reconciliação, gravada só com o sucesso do ciclo.
    mark: Option<String>,
    /// Reconciliação com JQL ou limite: confere o conjunto do filtro e poda
    /// o que saiu.
    prune: bool,
    /// O filtro (JQL, modo sprint ativa ou limite) mudou desde a última
    /// reconciliação (a poda grande é esperada).
    filter_changed: bool,
}

fn plan(cfg: &JiraConfig, url: &str, input: &TrackerInput, now: i64) -> Plan {
    let s = schedule(
        read_fingerprint(cfg, url),
        &FILTER_KEYS,
        &filter_fingerprint(cfg),
        input,
        now,
    );
    let filter = cfg.effective_jql();
    let wrap = |cond: &str| match filter.as_str() {
        "" => cond.to_string(),
        q => format!("({q}) AND {cond}"),
    };
    if s.full {
        // Abertas e fechadas nos últimos 30 dias, como no GitHub. A
        // categoria vai pelo id (3 = Done): o nome aparece traduzido.
        return Plan {
            jql: wrap("(statusCategory != 3 OR updated >= -30d)"),
            reread_all: s.reread_all,
            mark: s.mark,
            prune: !filter.is_empty() || cfg.issue_limit().is_some(),
            filter_changed: s.filter_changed,
        };
    }
    let since = input.last_ok_at.unwrap_or(now);
    // Minutos desde o último sucesso (arredondado para cima) mais a folga;
    // o prazo relativo é calculado pelo Jira, sem depender do fuso.
    let minutes = ((now - since).max(0) + 59_999) / 60_000 + INCREMENTAL_SLACK_MIN;
    Plan {
        jql: wrap(&format!("updated >= -{minutes}m")),
        reread_all: false,
        mark: None,
        prune: false,
        filter_changed: false,
    }
}

/// Pais lidos acima da issue adicionada pelo ID (sub-task → história →
/// épico, com folga).
const ADD_MAX_ANCESTORS: usize = 3;

/// `ACME-123`, `acme-123`, `123` ou um link `…/browse/ACME-123` → chave e
/// número do projeto. A mensagem de erro diz o que está errado (formato ou
/// chave de outro projeto).
pub fn normalize_issue_key(
    cfg: &JiraConfig,
    input: &str,
) -> std::result::Result<(String, i64), String> {
    let pk = cfg.project_key.trim();
    let raw = input.trim();
    let t = raw
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim();
    let invalid = || format!("chave inválida: \"{raw}\" (use {pk}-123 ou só o número)");
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let n = if digits(t) {
        t
    } else {
        let (prefix, n) = t.rsplit_once('-').ok_or_else(invalid)?;
        if prefix.is_empty() || !digits(n) {
            return Err(invalid());
        }
        if !prefix.eq_ignore_ascii_case(pk) {
            return Err(format!(
                "{}-{n} é de outro projeto: este projeto usa a chave {pk}",
                prefix.to_uppercase()
            ));
        }
        n
    };
    let key = format!("{pk}-{}", n.trim_start_matches('0'));
    let number = cfg.number_from_key(&key).ok_or_else(invalid)?;
    Ok((key, number))
}

/// Falha do `issue view` na adição pelo ID: o 404 vira "não existe" e o
/// 403, "sem acesso".
fn view_error(key: &str, e: &JiraError) -> String {
    match e {
        JiraError::Failed(m) if ct_proc::process::has_token(m, "404") => {
            format!("{key} não existe no Jira (ou a credencial não tem acesso a ela)")
        }
        JiraError::Forbidden(_) => {
            format!("a credencial do Jira não tem acesso a {key} (403)")
        }
        e => format!("Jira, {key}: {e}"),
    }
}

/// Falha da leitura de uma issue do GitLab na adição pelo ID (#466): o 404
/// vira "não existe" e o 403, "sem acesso".
fn gitlab_view_error(item: &str, e: &ct_gitlab::GitlabError) -> String {
    match e {
        ct_gitlab::GitlabError::Missing(_) => {
            format!("{item} não existe no GitLab (ou o token não tem acesso a ela)")
        }
        ct_gitlab::GitlabError::Forbidden(_) => {
            format!("o token do GitLab não tem acesso a {item} (403)")
        }
        e => format!("GitLab, {item}: {e}"),
    }
}

/// Por que o `issue_row` do GitLab recusou a issue: label de papel
/// `ignore` no mapa de labels, ou resposta incompleta.
fn gitlab_row_refused(item: &str, v: &serde_json::Value, cfg: &GitlabTrackerConfig) -> String {
    let ignored = v
        .get("labels")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|l| {
            l.as_str()
                .or_else(|| l.get("name").and_then(serde_json::Value::as_str))
        })
        .find(|l| cfg.label_role(l) == Some(ct_core::GitlabLabelRole::Ignore));
    match ignored {
        Some(l) => format!("{item} tem a label \"{l}\", que o mapa de labels do projeto ignora"),
        None => format!("GitLab, {item}: resposta sem os campos da issue"),
    }
}

/// Por que o `issue_row` recusou a issue: movida para outro projeto, tipo
/// ignorado pelo `type_map` ou resposta incompleta.
fn row_refused(key: &str, v: &serde_json::Value, cfg: &JiraConfig) -> String {
    let got = v
        .get("key")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if cfg.number_from_key(got).is_none() {
        return format!(
            "{key} é de outro projeto: o Jira a devolveu como {got}, e este projeto usa a chave {}",
            cfg.project_key
        );
    }
    let ty = v
        .pointer("/fields/issuetype/name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if cfg.type_map.get(ty) == Some(&ct_core::JiraTypeRole::Ignore) {
        return format!("{key} é do tipo \"{ty}\", que o mapa de tipos do projeto ignora");
    }
    format!("Jira, {key}: resposta sem os campos da issue")
}

/// Erro de um ciclo: a mensagem vai ao `sync_state` (nunca com a senha).
pub(crate) type CycleError = String;

/// Credenciais do ciclo.
struct Tokens {
    /// A do rastreador: a senha do Jira ou o token do GitLab.
    tracker: Arc<Secret>,
    /// O token do GitLab da forja (`None` sem forja GitLab; no GitLab +
    /// GitLab, o mesmo do rastreador).
    forge: Option<Arc<Secret>>,
}

/// O lado do rastreador de um ciclo.
enum Side {
    Jira(JiraConfig, JiraCli),
    Gitlab(GitlabTrackerConfig),
}

pub struct JiraGitlabSync {
    handle: SyncHandle,
    cfg: TrackerSyncConfig,
    /// Uma sincronização por vez (laço periódico × `sync.now`).
    running: Mutex<()>,
    /// Prontidão do último ciclo de cada projeto (`env.info.trackers`).
    readiness: Mutex<BTreeMap<i64, TrackerReadiness>>,
}

impl JiraGitlabSync {
    pub fn new(handle: SyncHandle, cfg: TrackerSyncConfig) -> Self {
        JiraGitlabSync {
            handle,
            cfg,
            running: Mutex::new(()),
            readiness: Mutex::new(BTreeMap::new()),
        }
    }

    /// O projeto é deste laço (rastreador Jira ou GitLab,
    /// [`TrackerKind::synced_by_env`]).
    pub fn handles(&self, project_id: i64) -> bool {
        self.handle
            .ledger()
            .get_project(project_id)
            .is_ok_and(|p| p.tracker.kind().synced_by_env())
    }

    /// Prontidão de cada projeto Jira ou GitLab atribuído, do último ciclo
    /// (sem rodar nada agora).
    pub fn readiness(&self) -> Vec<TrackerReadiness> {
        self.readiness
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// Todos os projetos Jira atribuídos. A falha de um não impede os
    /// outros: fica em `sync_state.last_error` e no resultado. É o ciclo do
    /// laço: a prontidão usa o token em cache (#236) e diz isso
    /// (`credential_cached`, #268).
    pub fn sync_all(&self) -> Result<Vec<ProjectSync>> {
        self.sync_all_with(false)
    }

    /// `sync.now` da UI (#268): o mesmo ciclo, mas com os tokens fora do
    /// cache antes, então o comando de credencial roda e a prontidão mostra
    /// o estado dele agora (um comando quebrado aparece como não pronto, com
    /// a dica do gpg-agent). Sem `project_id`, todos os projetos Jira.
    pub fn sync_now(&self, project_id: Option<i64>) -> Result<Vec<ProjectSync>> {
        match project_id {
            Some(id) => {
                let _one = self.running.lock().unwrap_or_else(|e| e.into_inner());
                Ok(vec![self.sync_one(id, true)?])
            }
            None => self.sync_all_with(true),
        }
    }

    fn sync_all_with(&self, fresh: bool) -> Result<Vec<ProjectSync>> {
        let _one = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<i64> = self
            .handle
            .ledger()
            .list_projects()?
            .iter()
            .filter(|p| p.tracker.kind().synced_by_env())
            .map(|p| p.id)
            .collect();
        self.readiness
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id, _| ids.contains(id));
        ids.into_iter().map(|id| self.sync_one(id, fresh)).collect()
    }

    /// Descrição crua da issue `number` (`issue view --raw`), para o "Ver
    /// issue" (#434): `{ title, description, url }`, com a `description` como
    /// o Jira a manda (wiki markup ou ADF; o hub converte). Nada é gravado.
    /// Síncrono: chame fora do runtime.
    ///
    /// No rastreador GitLab, a `description` já vem em Markdown
    /// ([`ct_gitlab::description_markdown`]).
    pub fn issue_description(&self, project_id: i64, number: i64) -> Result<serde_json::Value> {
        let project = self.handle.ledger().get_project(project_id)?;
        if let Some(gl) = project.tracker.gitlab() {
            let (v, _) = self.gitlab_issue(&project, gl, number, false)?;
            return Ok(json!({
                "title": v.get("title").cloned().unwrap_or_default(),
                "description": ct_gitlab::description_markdown(&v),
                "url": v.get("web_url").cloned().unwrap_or_default(),
            }));
        }
        let (_, conns) = self.jira_of(&project)?;
        let key = ct_core::item_key(&project.tracker_ref(), number);
        let cli = JiraCli::new(&self.cfg.jira_bin, &conns.jira_config_file())
            .with_deadline(self.cfg.view_deadline);
        let fail = |e: String| SessionsError::Invalid(format!("Jira, {key}: {e}"));
        let v = self
            .jira_call(&project, |t| cli.view(t, &key))
            .map_err(|e| fail(e.to_string()))?;
        Ok(json!({
            "title": v.pointer("/fields/summary").cloned().unwrap_or_default(),
            "description": v.pointer("/fields/description").cloned().unwrap_or_default(),
            "url": ct_core::item_url(&project.tracker_ref(), &conns.tracker_url(), number),
        }))
    }

    /// Fim do log do job `job_id` do GitLab (`jobs/:id/trace`, #134), com no
    /// máximo `max_bytes`, lido na hora com o token do GitLab do projeto.
    /// `Ok(None)` = o job não existe mais ou o token não alcança. Quem chama
    /// confere antes que o job está nos checks do espelho. Síncrono: chame
    /// fora do runtime.
    pub fn job_log_tail(
        &self,
        project_id: i64,
        job_id: i64,
        max_bytes: usize,
    ) -> Result<Option<String>> {
        let project = self.handle.ledger().get_project(project_id)?;
        let gl = project.forge.gitlab().cloned().ok_or_else(|| {
            SessionsError::Invalid(format!(
                "{}/{} não tem forja GitLab",
                project.gh_owner, project.gh_repo
            ))
        })?;
        let conns = self.handle.connections.project_connections(&project);
        if conns.forge.is_none() {
            return Err(SessionsError::Invalid(no_connection(&project, "GitLab")));
        }
        let cli = self.gitlab_cli(&conns);
        let path = project_path(&project, &gl);
        self.gitlab_call(&project, |t| {
            cli.job_trace_tail(t, &path, job_id, max_bytes)
        })
        .map_err(|e| SessionsError::Invalid(format!("GitLab, job {job_id}: {e}")))
    }

    /// Issue `number` fora do espelho, lida direto no Jira (`issue view`) e
    /// gravada no cache deste ambiente, para a sessão saber o épico dela
    /// (#143). Já no espelho, não chama o Jira. `Ok(None)` = o Jira
    /// respondeu, mas a issue é de um tipo ignorado ou de outro projeto.
    /// Síncrono: chame fora do runtime.
    ///
    /// No rastreador GitLab, a issue e a hierarquia dela (o pai) pelo glab.
    pub fn fetch_issue(&self, project_id: i64, number: i64) -> Result<Option<IssueRow>> {
        if let Some(i) = self.handle.ledger().get_issue(project_id, number)? {
            return Ok(Some(i));
        }
        let project = self.handle.ledger().get_project(project_id)?;
        if let Some(gl) = project.tracker.gitlab() {
            let (v, h) = self.gitlab_issue(&project, gl, number, true)?;
            let Some(row) = ct_gitlab::issue_row(&v, &h, gl) else {
                return Ok(None);
            };
            self.handle.ledger().apply_tracker_batch(&GithubSnapshot {
                project_id,
                issues: vec![row.clone()],
                synced_at: now_ms(),
                ..GithubSnapshot::default()
            })?;
            tracing::info!(
                "gitlab: {} lida direto no GitLab (fora do espelho) para a sessão",
                ct_core::item_ref(&project.tracker_ref(), number)
            );
            return Ok(Some(row));
        }
        let (jira, conns) = self.jira_of(&project)?;
        let key = ct_core::item_key(&project.tracker_ref(), number);
        let cli = JiraCli::new(&self.cfg.jira_bin, &conns.jira_config_file())
            .with_deadline(self.cfg.view_deadline);
        let fail = |e: String| SessionsError::Invalid(format!("Jira, {key}: {e}"));
        let v = self
            .jira_call(&project, |t| cli.view(t, &key))
            .map_err(|e| fail(e.to_string()))?;
        let Some(row) = issue_row(&v, &jira, &conns.jira_url()) else {
            return Ok(None);
        };
        self.handle.ledger().apply_tracker_batch(&GithubSnapshot {
            project_id,
            issues: vec![row.clone()],
            synced_at: now_ms(),
            ..GithubSnapshot::default()
        })?;
        tracing::info!("jira: {key} lida direto no Jira (fora do espelho) para a sessão");
        Ok(Some(row))
    }

    /// "Adicionar issue pelo ID" (#148): traz ao espelho deste ambiente a
    /// issue `key` (`ACME-123`, `123` ou o link `/browse/ACME-123`), fora do
    /// JQL do projeto, com os pais dela (o épico, pelo Epic Link ou pelo
    /// `parent`, e a história de uma sub-task), lidos com `issue view`. No
    /// ambiente de sync, as linhas sobem ao hub como `issue_mirror`, pelo
    /// outbox de sempre. Já no espelho, responde sem chamar o Jira.
    ///
    /// Não há lista própria de issues adicionadas: com work item, o
    /// `pinned_key` a mantém; sem, ela sai na próxima reconciliação com poda.
    ///
    /// Erros (`SessionsError::Invalid`, uma mensagem para cada caso): chave
    /// inválida, chave de outro projeto (digitada ou a issue movida), issue
    /// que não existe, tipo ignorado pelo `type_map`, credencial que falhou
    /// ou senha recusada, e as demais falhas do jira-cli. Síncrono: chame
    /// fora do runtime.
    ///
    /// No rastreador GitLab (#466), a referência é `grupo/projeto#12`, `#12`,
    /// `12` ou o link, e os pais vêm da hierarquia de work items
    /// ([`Self::add_gitlab_issue`]).
    pub fn add_issue(&self, project_id: i64, key: &str) -> Result<TrackerIssueAdded> {
        let project = self.handle.ledger().get_project(project_id)?;
        if let Some(gl) = project.tracker.gitlab().cloned() {
            return self.add_gitlab_issue(&project, &gl, key);
        }
        let (jira, conns) = self.jira_of(&project)?;
        let url = conns.jira_url();
        let (key, number) = normalize_issue_key(&jira, key).map_err(SessionsError::Invalid)?;
        let work_item =
            |l: &Ledger| -> Result<bool> { Ok(l.find_work_item(project_id, number)?.is_some()) };
        {
            let l = self.handle.ledger();
            if let Some(i) = l.get_issue(project_id, number)? {
                return Ok(TrackerIssueAdded {
                    key,
                    number,
                    title: i.title,
                    already: true,
                    ancestors: Vec::new(),
                    work_item: work_item(&l)?,
                    warning: None,
                });
            }
        }
        let cli = JiraCli::new(&self.cfg.jira_bin, &conns.jira_config_file())
            .with_deadline(self.cfg.view_deadline);
        let v = self
            .jira_call(&project, |t| cli.view(t, &key))
            .map_err(|e| SessionsError::Invalid(view_error(&key, &e)))?;
        let row = match issue_row(&v, &jira, &url) {
            Some(r) => r,
            None => return Err(SessionsError::Invalid(row_refused(&key, &v, &jira))),
        };

        // Pais: até o primeiro que já está no espelho. A falha de um deles
        // não impede a issue (fica no aviso).
        let mut rows = vec![row.clone()];
        let mut ancestors = Vec::new();
        let mut warning = None;
        let mut parent = row.parent_number;
        while let Some(p) = parent.filter(|_| ancestors.len() < ADD_MAX_ANCESTORS) {
            if p == number
                || ancestors.contains(&p)
                || self.handle.ledger().get_issue(project_id, p)?.is_some()
            {
                break;
            }
            let pkey = ct_core::item_key(&project.tracker_ref(), p);
            let parent_row = match self.jira_call(&project, |t| cli.view(t, &pkey)) {
                Ok(pv) => issue_row(&pv, &jira, &url).ok_or_else(|| row_refused(&pkey, &pv, &jira)),
                Err(e) => Err(view_error(&pkey, &e)),
            };
            match parent_row {
                Ok(r) => {
                    parent = r.parent_number;
                    ancestors.push(p);
                    rows.push(r);
                }
                Err(e) => {
                    tracing::warn!("jira: pai de {key} não lido: {e}");
                    warning = Some(format!("o pai {pkey} não foi lido: {e}"));
                    break;
                }
            }
        }

        let l = self.handle.ledger();
        l.apply_tracker_batch(&GithubSnapshot {
            project_id,
            issues: rows,
            synced_at: now_ms(),
            ..GithubSnapshot::default()
        })?;
        tracing::info!(
            "jira: {key} adicionada ao espelho pelo ID (pais lidos: {})",
            ancestors.len()
        );
        Ok(TrackerIssueAdded {
            key,
            number,
            title: row.title,
            already: false,
            ancestors,
            work_item: work_item(&l)?,
            warning,
        })
    }

    /// "Adicionar issue pelo ID" do rastreador GitLab (#466): a issue `input`
    /// e os pais dela (da hierarquia de work items, até o primeiro já no
    /// espelho), lidos pelo glab e gravados no espelho deste ambiente, como
    /// no Jira. Fora do filtro do cadastro, sem work item, ela sai na próxima
    /// reconciliação com poda. Já no espelho, responde sem chamar o GitLab.
    ///
    /// Erros (`SessionsError::Invalid`): referência inválida ou de outro
    /// projeto, issue que não existe (ou que o token não alcança), issue com
    /// label de papel `ignore`, sem conexão do GitLab e as demais falhas do
    /// glab.
    fn add_gitlab_issue(
        &self,
        project: &Project,
        gl: &GitlabTrackerConfig,
        input: &str,
    ) -> Result<TrackerIssueAdded> {
        let project_id = project.id;
        let path = crate::gitlab_tracker::issues_path(project, gl);
        let number = crate::gitlab_tracker::normalize_issue_ref(&path, input)
            .map_err(SessionsError::Invalid)?;
        let tref = project.tracker_ref();
        let key = ct_core::item_ref(&tref, number);
        let work_item =
            |l: &Ledger| -> Result<bool> { Ok(l.find_work_item(project_id, number)?.is_some()) };
        {
            let l = self.handle.ledger();
            if let Some(i) = l.get_issue(project_id, number)? {
                return Ok(TrackerIssueAdded {
                    key,
                    number,
                    title: i.title,
                    already: true,
                    ancestors: Vec::new(),
                    work_item: work_item(&l)?,
                    warning: None,
                });
            }
        }
        let conns = self.handle.connections.project_connections(project);
        if conns.get(ProviderKind::Gitlab).is_none() {
            return Err(SessionsError::Invalid(no_connection(project, "GitLab")));
        }
        let cli = self.gitlab_cli(&conns);
        // A issue e a hierarquia dela; o 404 da hierarquia não é sumiço.
        let read = |n: i64| -> std::result::Result<IssueRow, String> {
            let r = ct_core::item_ref(&tref, n);
            let v = self
                .gitlab_call(project, |t| cli.issue(t, &path, n))
                .map_err(|e| gitlab_view_error(&r, &e))?;
            let h = self
                .gitlab_call(project, |t| cli.hierarchy(t, &path, n))
                .map_err(|e| match e {
                    ct_gitlab::GitlabError::Missing(m) => format!("GitLab, {r}: {m}"),
                    e => gitlab_view_error(&r, &e),
                })?;
            ct_gitlab::issue_row(&v, &h, gl).ok_or_else(|| gitlab_row_refused(&r, &v, gl))
        };
        let row = read(number).map_err(SessionsError::Invalid)?;

        // Pais: até o primeiro que já está no espelho. A falha de um deles
        // não impede a issue (fica no aviso).
        let mut rows = vec![row.clone()];
        let mut ancestors = Vec::new();
        let mut warning = None;
        let mut parent = row.parent_number;
        while let Some(p) = parent.filter(|_| ancestors.len() < ADD_MAX_ANCESTORS) {
            if p == number
                || ancestors.contains(&p)
                || self.handle.ledger().get_issue(project_id, p)?.is_some()
            {
                break;
            }
            match read(p) {
                Ok(r) => {
                    parent = r.parent_number;
                    ancestors.push(p);
                    rows.push(r);
                }
                Err(e) => {
                    tracing::warn!("gitlab: pai de {key} não lido: {e}");
                    warning = Some(format!(
                        "o pai {} não foi lido: {e}",
                        ct_core::item_ref(&tref, p)
                    ));
                    break;
                }
            }
        }

        let l = self.handle.ledger();
        l.apply_tracker_batch(&GithubSnapshot {
            project_id,
            issues: rows,
            synced_at: now_ms(),
            ..GithubSnapshot::default()
        })?;
        tracing::info!(
            "gitlab: {key} adicionada ao espelho pelo ID (pais lidos: {})",
            ancestors.len()
        );
        Ok(TrackerIssueAdded {
            key,
            number,
            title: row.title,
            already: false,
            ancestors,
            work_item: work_item(&l)?,
            warning,
        })
    }

    /// O cadastro Jira do projeto e as conexões dele neste ambiente (#277):
    /// a URL, o `config_file` e a credencial vêm da conexão. Sem rastreador
    /// Jira ou sem a conexão, erro que diz o que falta.
    fn jira_of(&self, project: &Project) -> Result<(JiraConfig, ResolvedConnections)> {
        let Some(jira) = project.tracker.jira().cloned() else {
            return Err(SessionsError::Invalid("projeto sem rastreador Jira".into()));
        };
        let conns = self.handle.connections.project_connections(project);
        if conns.tracker.is_none() {
            return Err(SessionsError::Invalid(no_connection(project, "Jira")));
        }
        Ok((jira, conns))
    }

    /// A issue `number` do rastreador GitLab, lida agora pelo glab, e a
    /// hierarquia dela (só com `hierarchy`; senão, vazia).
    fn gitlab_issue(
        &self,
        project: &Project,
        gl: &GitlabTrackerConfig,
        number: i64,
        hierarchy: bool,
    ) -> Result<(serde_json::Value, ct_gitlab::Hierarchy)> {
        let conns = self.handle.connections.project_connections(project);
        if conns.get(ProviderKind::Gitlab).is_none() {
            return Err(SessionsError::Invalid(no_connection(project, "GitLab")));
        }
        let cli = self.gitlab_cli(&conns);
        let path = crate::gitlab_tracker::issues_path(project, gl);
        let item = ct_core::item_ref(&project.tracker_ref(), number);
        let fail =
            |e: ct_gitlab::GitlabError| SessionsError::Invalid(format!("GitLab, {item}: {e}"));
        let v = self
            .gitlab_call(project, |t| cli.issue(t, &path, number))
            .map_err(fail)?;
        let h = match hierarchy {
            true => self
                .gitlab_call(project, |t| cli.hierarchy(t, &path, number))
                .map_err(fail)?,
            false => ct_gitlab::Hierarchy::default(),
        };
        Ok((v, h))
    }

    /// Um projeto, como no laço (token em cache).
    pub fn sync_project(&self, project_id: i64) -> Result<ProjectSync> {
        let _one = self.running.lock().unwrap_or_else(|e| e.into_inner());
        self.sync_one(project_id, false)
    }

    /// Token de um lado do projeto pelo cache do ambiente (#236): a fonte
    /// (comando, secret ou arquivo, #274) só é consultada sem token em
    /// cache. O secret vem do cache de secrets do ambiente, no projeto.
    /// `true` = veio do cache.
    fn side_token(
        &self,
        project: &Project,
        key: &str,
        what: &'static str,
        source: Option<ct_core::EnvSource>,
    ) -> std::result::Result<(Arc<Secret>, bool), String> {
        let source = source.map_or(CredentialSource::None, |s| s.source);
        let lookup = self.handle.connections.secret_lookup(project);
        self.handle
            .connections
            .resolver()
            .token_and_origin(Ask {
                key,
                what,
                source: &source,
                lookup: &lookup,
                deadline: self.cfg.credential_deadline,
                cli: None,
            })
            .map_err(|e| e.to_string())
    }

    /// Token do Jira do projeto ([`Self::side_token`]).
    fn jira_token(&self, project: &Project) -> std::result::Result<(Arc<Secret>, bool), String> {
        let source = self.handle.connections.jira_source(project);
        self.side_token(project, &jira_key(project.id), "Jira", source)
    }

    /// Token do GitLab do projeto ([`Self::side_token`]).
    fn gitlab_token(&self, project: &Project) -> std::result::Result<(Arc<Secret>, bool), String> {
        let source = self.handle.connections.gitlab_source(project);
        self.side_token(project, &gitlab_key(project.id), "GitLab", source)
    }

    /// Roda `op` com o jira-cli e o token do projeto. Recusa de autenticação
    /// (401) descarta o token do cache e tenta uma vez com um token novo; o
    /// 403 (acesso negado ao item) não mexe no cache (#265).
    fn jira_call<T>(
        &self,
        project: &Project,
        op: impl Fn(&Secret) -> std::result::Result<T, JiraError>,
    ) -> std::result::Result<T, JiraError> {
        let source = self
            .handle
            .connections
            .jira_source(project)
            .map_or(CredentialSource::None, |s| s.source);
        let lookup = self.handle.connections.secret_lookup(project);
        self.handle.connections.resolver().with_refresh(
            Ask {
                key: &jira_key(project.id),
                what: "Jira",
                source: &source,
                lookup: &lookup,
                deadline: self.cfg.credential_deadline,
                cli: None,
            },
            |e: &JiraError| matches!(e, JiraError::Unauthorized),
            op,
        )
    }

    /// Roda `op` com o token do GitLab do projeto, como o
    /// [`Self::jira_call`]: a recusa (401) descarta o token do cache e tenta
    /// uma vez com um novo.
    fn gitlab_call<T>(
        &self,
        project: &Project,
        op: impl Fn(&Secret) -> std::result::Result<T, ct_gitlab::GitlabError>,
    ) -> std::result::Result<T, ct_gitlab::GitlabError> {
        let source = self
            .handle
            .connections
            .gitlab_source(project)
            .map_or(CredentialSource::None, |s| s.source);
        let lookup = self.handle.connections.secret_lookup(project);
        self.handle.connections.resolver().with_refresh(
            Ask {
                key: &gitlab_key(project.id),
                what: "GitLab",
                source: &source,
                lookup: &lookup,
                deadline: self.cfg.credential_deadline,
                cli: None,
            },
            |e: &ct_gitlab::GitlabError| matches!(e, ct_gitlab::GitlabError::Unauthorized),
            op,
        )
    }

    /// Um ciclo do projeto. `fresh`: os tokens saem do cache antes da
    /// prontidão, e o comando de credencial roda de novo (#268).
    fn sync_one(&self, project_id: i64, fresh: bool) -> Result<ProjectSync> {
        if fresh {
            self.handle
                .connections
                .resolver()
                .invalidate(&jira_key(project_id));
            self.handle
                .connections
                .resolver()
                .invalidate(&gitlab_key(project_id));
        }
        let failed = |error: &str| ProjectSync {
            project_id,
            ok: false,
            error: Some(error.to_string()),
            issues: 0,
            prs: 0,
            status_changes: 0,
            hub_sent: None,
            hub_error: None,
        };
        let project = {
            let l = self.handle.ledger();
            if !l.project_active(project_id)? {
                return Ok(failed("projeto não atribuído a este ambiente"));
            }
            l.get_project(project_id)?
        };
        // A credencial vem de `[credentials]` deste ambiente (#143)?
        let from_env = |s: Option<ct_core::EnvSource>| s.is_some_and(|s| s.from_env);
        let jira_from_env = from_env(self.handle.connections.jira_source(&project));
        let gitlab_from_env = from_env(self.handle.connections.gitlab_source(&project));
        // URL, `config_file`, host e fontes vêm das conexões (#277).
        let conns = self.handle.connections.project_connections(&project);
        let now = now_ms();
        // O lado do rastreador: o jira-cli ou o glab (#463).
        let side = match &project.tracker {
            TrackerConfig::Jira(jira) => {
                let cli = JiraCli::new(&self.cfg.jira_bin, &conns.jira_config_file())
                    .with_deadline(self.cfg.view_deadline)
                    .with_list_deadline(self.cfg.list_deadline)
                    .with_list_retry_waits(self.cfg.list_retry_waits.clone());
                Side::Jira(jira.clone(), cli)
            }
            TrackerConfig::Gitlab(gl) => Side::Gitlab(gl.clone()),
            TrackerConfig::Github(_) => {
                return Ok(failed("projeto sem rastreador Jira nem GitLab"));
            }
        };
        let tag = project.tracker.kind().as_str();

        let gitlab = project.forge.gitlab().cloned();
        let (mut readiness, tokens) = self.check(&project, &conns, &side, gitlab.as_ref(), now);
        // Token do GitLab para as discussões dos MRs, lidas depois do
        // `apply_github` (#134).
        let gl_token_after = tokens.as_ref().ok().and_then(|t| t.forge.clone());
        readiness.jira.credential_from_env = jira_from_env;
        readiness.gitlab.credential_from_env = gitlab_from_env;
        let slug = format!("{}/{}", project.gh_owner, project.gh_repo);
        // Issues gravadas nos lotes do ciclo.
        let mut batched = 0;
        type Read = (GithubSnapshot, Vec<(String, String)>, Option<Pruned>);
        let fetched: std::result::Result<Read, CycleError> = match tokens {
            Err(e) => Err(e),
            Ok(tokens) => {
                // Lock curto para ler; o jira-cli e o glab rodam sem ele, e
                // cada lote toma o lock só para gravar.
                let input = TrackerInput::load(&self.handle.ledger(), &project)?;
                let batch_size = self.cfg.batch_size.max(1);
                let mut last_sent = None;
                let mut on_batch = |rows: Vec<IssueRow>, done: usize, total: usize| {
                    if !rows.is_empty() {
                        let a = self
                            .handle
                            .ledger()
                            .apply_tracker_batch(&GithubSnapshot {
                                project_id,
                                issues: rows,
                                prs: Vec::new(),
                                etags: Vec::new(),
                                synced_at: now,
                                ..GithubSnapshot::default()
                            })
                            .map_err(|e| e.to_string())?;
                        batched += a.issues;
                    }
                    if done > 0 && total > batch_size {
                        tracing::info!("{tag}: {slug} {done} de {total} issues lidas");
                    }
                    let progress = TrackerProgress {
                        done: done as i64,
                        total: total as i64,
                        started_at: now,
                    };
                    self.progress(project_id, &readiness, progress, &mut last_sent)
                };
                let read = match &side {
                    Side::Jira(jira, cli) => fetch(
                        cli,
                        &tokens.tracker,
                        jira,
                        &conns.jira_url(),
                        &project,
                        &input,
                        now,
                        batch_size,
                        &mut on_batch,
                    ),
                    Side::Gitlab(gl) => crate::gitlab_tracker::fetch(
                        &self.gitlab_cli(&conns),
                        &tokens.tracker,
                        gl,
                        &project,
                        &input,
                        now,
                        batch_size,
                        &mut on_batch,
                    ),
                };
                read.and_then(|f| {
                    if f.total > 0 {
                        tracing::info!(
                            "{tag}: {slug} {} de {} issues lidas em {} s{}",
                            f.total - f.failed.len(),
                            f.total,
                            (now_ms() - now) / 1000,
                            match f.failed.len() {
                                0 => String::new(),
                                n => format!(" ({n} com falha)"),
                            }
                        );
                    }
                    let mut snap = GithubSnapshot {
                        project_id,
                        issues: Vec::new(),
                        prs: Vec::new(),
                        etags: f.etags,
                        synced_at: now,
                        me: readiness.jira.me.clone(),
                        ..GithubSnapshot::default()
                    };
                    if let (Some(gl), Some(t)) = (&gitlab, &tokens.forge) {
                        let glab = self.gitlab_cli(&conns);
                        snap.prs = fetch_mrs(&glab, t, &project, gl, &input)?;
                        snap.pr_checks = Some(fetch_mr_checks(
                            &glab,
                            t,
                            &project_path(&project, gl),
                            &snap.prs,
                            &input.checks,
                        ));
                    }
                    Ok((snap, f.failed, f.pruned))
                })
            }
        };
        // Recusa de autenticação no ciclo (401): o token em cache sai, e o
        // próximo ciclo resolve de novo. Outras falhas, o 403 inclusive,
        // mantêm o cache (#265).
        if let Err(e) = &fetched {
            if e.contains("recusou") {
                self.handle
                    .connections
                    .resolver()
                    .invalidate(&jira_key(project.id));
                self.handle
                    .connections
                    .resolver()
                    .invalidate(&gitlab_key(project.id));
            }
        }
        let result = match fetched {
            Ok((snap, failed, pruned)) => {
                let applied = self.handle.ledger().apply_github(&snap)?;
                if let (Some(gl), Some(t)) = (&gitlab, &gl_token_after) {
                    self.sync_mr_reviews(&project, &conns, gl, t, &snap.prs)?;
                }
                if let Some(p) = pruned.filter(|p| !p.removed.is_empty() || !p.kept.is_empty()) {
                    let n = self
                        .handle
                        .ledger()
                        .remove_tracker_issues(project_id, &p.removed)?;
                    let filter = match side {
                        Side::Jira(..) => "do JQL",
                        Side::Gitlab(_) => "do filtro",
                    };
                    tracing::info!(
                        "{tag}: {slug} {n} issue(s) fora {filter} removidas do espelho \
                         ({} mantidas por ter work item)",
                        p.kept.len()
                    );
                }
                for (wi, status) in &applied.status_changes {
                    self.handle.notify(
                        "work_item_status",
                        json!({ "work_item_id": wi, "status": status }),
                    );
                }
                // O ciclo conta como concluído (o cursor avança), com aviso
                // das issues não lidas, que o próximo ciclo lê de novo.
                let warning = failed_warning(&failed);
                if let Some(w) = &warning {
                    tracing::warn!("{tag}: {slug}: {w}");
                    self.handle.ledger().record_sync_warning(project_id, w)?;
                }
                ProjectSync {
                    project_id,
                    ok: true,
                    error: warning,
                    issues: batched + applied.issues,
                    prs: applied.prs,
                    status_changes: applied.status_changes.len(),
                    hub_sent: None,
                    hub_error: None,
                }
            }
            Err(msg) => {
                self.handle.ledger().record_sync_error(project_id, &msg)?;
                failed(&msg)
            }
        };

        let last_ok_at = {
            let l = self.handle.ledger();
            // Só no ambiente de sync (o ledger confere `sync_role`).
            l.enqueue_tracker_status(project_id, &readiness)?;
            l.sync_state(project_id)?.and_then(|s| s.last_ok_at)
        };
        self.readiness
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(project_id, readiness);
        self.handle.notify(
            "sync_status",
            json!({ "project_id": project_id, "ok": result.ok,
                    "last_ok_at": last_ok_at, "error": result.error }),
        );
        Ok(result)
    }

    /// Progresso da leitura: vai já na prontidão local (`env.info`) e, no
    /// máximo a cada `PROGRESS_EVERY_MS`, no `tracker_status` do outbox (só
    /// no ambiente de sync; a linha pendente é substituída pela nova).
    fn progress(
        &self,
        project_id: i64,
        readiness: &TrackerReadiness,
        progress: TrackerProgress,
        last_sent: &mut Option<i64>,
    ) -> std::result::Result<(), CycleError> {
        let r = TrackerReadiness {
            progress: Some(progress),
            ..readiness.clone()
        };
        let t = now_ms();
        if last_sent.is_none_or(|s| t - s >= PROGRESS_EVERY_MS) {
            self.handle
                .ledger()
                .enqueue_tracker_status(project_id, &r)
                .map_err(|e| e.to_string())?;
            *last_sent = Some(t);
        }
        self.readiness
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(project_id, r);
        Ok(())
    }

    /// Discussões não resolvidas e pedidos de mudança dos MRs abertos cujo
    /// `updated_at` mudou desde a última leitura (#134), lidos sem o lock e
    /// gravados de uma vez (no ambiente de sync, o MR sobe de novo ao hub).
    /// A falha num MR não derruba o ciclo: fica para o próximo.
    fn sync_mr_reviews(
        &self,
        project: &Project,
        conns: &ResolvedConnections,
        gl: &GitlabConfig,
        token: &Secret,
        prs: &[PrRow],
    ) -> Result<()> {
        let targets = self.handle.ledger().mr_review_targets(project.id)?;
        if targets.is_empty() {
            return Ok(());
        }
        let mut urls = HashMap::new();
        for t in &targets {
            let url = match prs.iter().find(|p| p.number == t.number) {
                Some(p) => Some(p.url.clone()),
                None => self
                    .handle
                    .ledger()
                    .get_pr(project.id, t.number)?
                    .map(|p| p.url),
            };
            urls.extend(url.map(|u| (t.number, u)));
        }
        let reviews = fetch_mr_reviews(
            &self.gitlab_cli(conns),
            token,
            &project_path(project, gl),
            &targets,
            &urls,
        );
        if !reviews.is_empty() {
            self.handle
                .ledger()
                .apply_pr_reviews(project.id, &reviews)?;
        }
        Ok(())
    }

    fn gitlab_cli(&self, conns: &ResolvedConnections) -> Glab {
        self.cfg.gitlab().cli(conns)
    }

    /// Prontidão do rastreador e da forja (§8.4) e as credenciais do
    /// ciclo. No Jira + GitLab, o jira-cli (senha do Jira) e o glab (token
    /// do GitLab, se a forja for GitLab): cada lado para no primeiro item
    /// que impede a leitura, e os dois são conferidos sempre, para a
    /// prontidão mostrar tudo; o ciclo só segue com os dois prontos. `jira
    /// me` falhando só fica anotado (no jira-cli 1.7.0 ele não fala com o
    /// servidor). No GitLab + GitLab (#463), o glab uma vez, com o escopo
    /// `api` do token, e o mesmo token nos dois lados.
    fn check(
        &self,
        project: &Project,
        conns: &ResolvedConnections,
        side: &Side,
        gitlab: Option<&GitlabConfig>,
        now: i64,
    ) -> (TrackerReadiness, std::result::Result<Tokens, CycleError>) {
        let mut r = TrackerReadiness {
            owner: project.gh_owner.clone(),
            repo: project.gh_repo.clone(),
            checked_at: now,
            ..TrackerReadiness::default()
        };
        let check_gitlab = |r: &mut TrackerReadiness, scope: bool| {
            let t = self.check_gitlab(&mut r.gitlab, project, conns, scope);
            if let Err(e) = &t {
                r.gitlab.error.get_or_insert_with(|| e.clone());
            }
            t
        };
        let tokens = match side {
            Side::Jira(_, cli) => {
                let token = self.check_jira(&mut r.jira, project, conns, cli);
                if let Err(e) = &token {
                    r.jira.error.get_or_insert_with(|| e.clone());
                }
                let gl_token = match gitlab {
                    None => Ok(None),
                    Some(_) => check_gitlab(&mut r, false).map(Some),
                };
                token.and_then(|tracker| gl_token.map(|forge| Tokens { tracker, forge }))
            }
            Side::Gitlab(_) => check_gitlab(&mut r, true).map(|t| Tokens {
                tracker: t.clone(),
                forge: Some(t),
            }),
        };
        (r, tokens)
    }

    /// Prontidão do glab: versão, credencial e `glab api version` com o
    /// token (confere host e token numa chamada leve). O token vem do cache
    /// do ambiente: a fonte não é consultada a cada ciclo (#236). Com
    /// `scope` (rastreador GitLab, #463), o token precisa do escopo `api`,
    /// com que as sessões criam issues pelo glab; o GitLab que não diz os
    /// escopos do token não impede.
    fn check_gitlab(
        &self,
        g: &mut GitlabReadiness,
        project: &Project,
        conns: &ResolvedConnections,
        scope: bool,
    ) -> std::result::Result<Arc<Secret>, CycleError> {
        let cli = self.gitlab_cli(conns);
        g.cli = Some(cli.version().map_err(|e| e.to_string())?);
        if conns.get(ProviderKind::Gitlab).is_none() {
            return Err(no_connection(project, "GitLab"));
        }
        let (token, cached) = self.gitlab_token(project)?;
        g.credential_ok = true;
        g.credential_cached = cached;
        cli.api_version(&token).map_err(|e| e.to_string())?;
        g.api_ok = true;
        if scope {
            let scopes = match cli.token_scopes(&token) {
                Ok(s) => s,
                // O token vale, mas não pode ler os próprios dados.
                Err(ct_gitlab::GitlabError::Forbidden(_)) => None,
                Err(e) => return Err(e.to_string()),
            };
            if let Some(scopes) = scopes {
                let ok = scopes.iter().any(|s| s == "api");
                g.api_scope = Some(ok);
                if !ok {
                    let has = match scopes.join(", ") {
                        s if s.is_empty() => "nenhum".to_string(),
                        s => s,
                    };
                    return Err(format!(
                        "o token do GitLab não tem o escopo api (tem: {has}): as sessões criam \
                         issues pelo glab; gere um token com o escopo api"
                    ));
                }
            }
        }
        Ok(token)
    }

    fn check_jira(
        &self,
        j: &mut JiraReadiness,
        project: &Project,
        conns: &ResolvedConnections,
        cli: &JiraCli,
    ) -> std::result::Result<Arc<Secret>, CycleError> {
        j.cli = Some(cli.version().map_err(|e| e.to_string())?);
        if conns.tracker.is_none() {
            return Err(no_connection(project, "Jira"));
        }
        j.config_present = cli.config_path().is_file();
        if !j.config_present {
            let path = match conns.jira_config_file().as_str() {
                "" => ct_jira::DEFAULT_CONFIG.to_string(),
                f => f.to_string(),
            };
            return Err(JiraError::ConfigMissing(path).to_string());
        }
        let server = cli.config_server();
        let url = conns.jira_url();
        j.server_matches = server.as_deref().map(normalize_url) == Some(normalize_url(&url));
        if !j.server_matches {
            return Err(format!(
                "o server da configuração do jira-cli ({}) não é a URL da conexão do Jira ({url}): \
                 rode \"jira init\" no ambiente com a URL da conexão",
                server.as_deref().unwrap_or("ausente"),
            ));
        }
        // Catálogo do mesmo servidor da conexão; sem a seção, lista vazia.
        j.custom_fields = cli.config_custom_fields();
        let (token, cached) = self.jira_token(project)?;
        j.credential_ok = true;
        j.credential_cached = cached;
        match cli.me(&token) {
            Ok(me) => {
                j.me_ok = true;
                // O "eu" do filtro "só minhas" (#149).
                j.me = Some(me).filter(|m| !m.is_empty());
            }
            Err(e) => j.error = Some(format!("jira me: {e}")),
        }
        let info = cli.server_info(&token).map_err(|e| e.to_string())?;
        j.server_version = server_version(&info);
        Ok(token)
    }
}

/// O projeto não tem a conexão `what` (Jira ou GitLab) neste ambiente
/// (#277): cadastro sem conexão, ou conexão fora do último pull.
fn no_connection(project: &Project, what: &str) -> String {
    format!(
        "{}/{} sem conexão do {what} neste ambiente: escolha a conexão em Hub › Projetos \
         (ou aguarde o próximo pull da configuração)",
        project.gh_owner, project.gh_repo
    )
}

/// `https://Jira.X/` e `https://jira.x` são o mesmo servidor.
fn normalize_url(u: &str) -> String {
    u.trim().trim_end_matches('/').to_lowercase()
}

/// O que a leitura do Jira deixa para o fim do ciclo (os lotes já foram
/// gravados): as ETags (marca da reconciliação e chaves a ler de novo) e as
/// leituras que falharam (`(chave, erro)`).
pub(crate) struct Fetched {
    pub(crate) etags: Vec<(String, String)>,
    pub(crate) failed: Vec<(String, String)>,
    /// Issues a ler no ciclo.
    pub(crate) total: usize,
    /// Poda da reconciliação (`None` = não houve).
    pub(crate) pruned: Option<Pruned>,
}

/// Issues fora do filtro: as que saem do espelho e as que ficam por ter
/// work item (lidas pela chave nos ciclos seguintes, `pinned_key`).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Pruned {
    pub(crate) removed: Vec<i64>,
    pub(crate) kept: Vec<i64>,
}

/// Recebe cada lote lido, com o progresso `(lidas, total)`; um lote vazio
/// com `0` lidas marca o início. Durante a listagem, vem vazio com
/// `(chaves listadas, 0)`.
pub(crate) type OnBatch<'a> =
    dyn FnMut(Vec<IssueRow>, usize, usize) -> std::result::Result<(), CycleError> + 'a;

/// Busca o projeto no Jira: lista o recorte do ciclo e lê cada issue nova ou
/// que mudou desde o cache, em lotes de `batch_size` entregues ao
/// `on_batch` (que grava). A marca da reconciliação e as chaves a ler de
/// novo só vão no `Fetched`, gravado no fim do ciclo.
#[allow(clippy::too_many_arguments)]
fn fetch(
    cli: &JiraCli,
    token: &Secret,
    jira: &JiraConfig,
    url: &str,
    project: &Project,
    input: &TrackerInput,
    now: i64,
    batch_size: usize,
    on_batch: &mut OnBatch<'_>,
) -> std::result::Result<Fetched, CycleError> {
    let plan = plan(jira, url, input, now);
    let slug = format!("{}/{}", project.gh_owner, project.gh_repo);
    let mut progress_err = None;
    let listed = list_logged(
        cli,
        token,
        &ListQuery {
            project: jira.project_key.clone(),
            jql: plan.jql.clone(),
            limit: jira.issue_limit(),
        },
        &slug,
        &mut |n| {
            if progress_err.is_none() {
                progress_err = on_batch(Vec::new(), n, 0).err();
            }
        },
    )
    .map_err(|e| e.to_string())?;
    if let Some(e) = progress_err {
        return Err(e);
    }
    let mut seen = HashSet::new();
    let mut keys: Vec<String> = listed
        .iter()
        .filter_map(|v| list_entry(v, jira))
        .filter(|e| seen.insert(e.number))
        .filter(|e| {
            plan.reread_all
                || e.updated_at.is_none()
                || input.cached.get(&e.number).map(|c| c.updated_at) != e.updated_at
        })
        .map(|e| e.key)
        .collect();
    // No incremental, as que o último ciclo não leu (o recorte por
    // `updated` não as traria de novo). Na reconciliação, a listagem já
    // traz as que existem (fora do cache ou com outro `updated`), e a chave
    // que sumiu do Jira sai da lista.
    if plan.mark.is_none() {
        for k in &input.retry {
            if jira.number_from_key(k).is_some_and(|n| seen.insert(n)) {
                keys.push(k.clone());
            }
        }
    }
    // As de fora do JQL mantidas por ter work item: a listagem nunca as
    // traz, então são lidas pela chave em todo ciclo.
    for k in &input.pinned {
        if jira.number_from_key(k).is_some_and(|n| seen.insert(n)) {
            keys.push(k.clone());
        }
    }

    let total = keys.len();
    if total > 0 {
        on_batch(Vec::new(), 0, total)?;
    }
    let in_a_row = AtomicUsize::new(0);
    let mut failed = Vec::new();
    let mut done = 0;
    let mut applied = HashMap::new();
    let mut parents = HashSet::new();
    for chunk in keys.chunks(batch_size.max(1)) {
        let read = view_all(cli, token, chunk, &in_a_row);
        done += read.ok.len() + read.failed.len();
        for (key, e) in read.failed {
            tracing::warn!(
                "jira: {}/{} {key} não lida: {e}",
                project.gh_owner,
                project.gh_repo
            );
            failed.push((key, e.to_string()));
        }
        let rows = batch_rows(read.ok, jira, url, input, &mut applied, &mut parents);
        // O que o lote leu fica gravado mesmo se o ciclo cair agora.
        on_batch(rows, done, total)?;
        if let Some(e) = read.fatal {
            return Err(e);
        }
    }

    // Poda: só na reconciliação com JQL ou limite, com todas as leituras do ciclo
    // feitas e com algo já espelhado antes do ciclo (no primeiro, tudo o que
    // foi lido veio do próprio JQL).
    let pruned = if plan.prune && !input.cached.is_empty() {
        match list_logged(
            cli,
            token,
            &ListQuery {
                project: jira.project_key.clone(),
                jql: jira.effective_jql(),
                limit: jira.issue_limit(),
            },
            &slug,
            &mut |_| {},
        ) {
            Err(e) => {
                tracing::warn!("jira: {slug} listagem do JQL falhou, sem poda: {e}");
                None
            }
            Ok(listed) => {
                let inside: HashSet<i64> = listed
                    .iter()
                    .filter_map(|v| list_entry(v, jira))
                    .map(|e| e.number)
                    .collect();
                prune_plan(
                    JIRA_TAG,
                    &slug,
                    &inside,
                    input,
                    &applied,
                    plan.filter_changed,
                )
            }
        }
    } else {
        None
    };

    let mut etags: Vec<(String, String)> = plan
        .mark
        .map(|m| (full_mark_key(&project.gh_owner, &project.gh_repo), m))
        .into_iter()
        .collect();
    if let Some(p) = &pruned {
        let kept: Vec<String> = p
            .kept
            .iter()
            .map(|n| format!("{}-{n}", jira.project_key))
            .collect();
        etags.push((
            pinned_key(&project.gh_owner, &project.gh_repo),
            kept.join(" "),
        ));
    }
    if !failed.is_empty() || !input.retry.is_empty() {
        let retry: Vec<&str> = failed.iter().map(|(k, _)| k.as_str()).collect();
        etags.push((
            retry_key(&project.gh_owner, &project.gh_repo),
            retry.join(" "),
        ));
    }
    Ok(Fetched {
        etags,
        failed,
        total,
        pruned,
    })
}

/// `issue list` com o log do ciclo: cada nova tentativa de página e, a cada
/// `LIST_LOG_EVERY_PAGES` páginas, as chaves listadas até ali (também
/// entregues ao `on_listed`, a cada página). As novas tentativas ficam no
/// [`JiraCli::list_with`]; a reconciliação, o incremental e a listagem da
/// poda passam todos por aqui.
fn list_logged(
    cli: &JiraCli,
    token: &Secret,
    q: &ListQuery,
    slug: &str,
    on_listed: &mut dyn FnMut(usize),
) -> std::result::Result<Vec<serde_json::Value>, JiraError> {
    cli.list_with(token, q, &mut |e| match e {
        ListEvent::Page { offset, listed } => {
            if (offset / PAGE_SIZE + 1).is_multiple_of(LIST_LOG_EVERY_PAGES) {
                tracing::info!("jira: {slug} listando… {listed} chaves");
            }
            on_listed(listed);
        }
        ListEvent::Retry {
            offset,
            attempt,
            of,
            error,
            ..
        } => tracing::warn!(
            "jira: {slug} página {offset} da listagem falhou ({error}), tentando de novo \
             ({attempt}/{of})"
        ),
    })
}

/// O rastreador nos logs do ciclo: o prefixo e o nome do filtro.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tag {
    pub(crate) tracker: &'static str,
    pub(crate) filter: &'static str,
}

const JIRA_TAG: Tag = Tag {
    tracker: "jira",
    filter: "JQL",
};

/// Quais issues do espelho saem por estar fora do filtro (`inside` = o que
/// a listagem com o filtro trouxe). Ficam as com work item e os ancestrais
/// delas (o épico de uma sub-issue com work item). `None` = sem poda:
/// listagem vazia (provável erro) ou, com o filtro (JQL, modo e limite;
/// labels, milestone e limite no GitLab) igual ao do último ciclo, poda de
/// mais de `PRUNE_MAX_SHARE` do espelho.
pub(crate) fn prune_plan(
    tag: Tag,
    slug: &str,
    inside: &HashSet<i64>,
    input: &TrackerInput,
    applied: &HashMap<i64, IssueRow>,
    filter_changed: bool,
) -> Option<Pruned> {
    let Tag { tracker, filter } = tag;
    if inside.is_empty() {
        tracing::warn!("{tracker}: {slug} a listagem do {filter} veio vazia, sem poda");
        return None;
    }
    let row = |n: i64| applied.get(&n).or_else(|| input.cached.get(&n));
    let mut mirror: Vec<i64> = input
        .cached
        .keys()
        .chain(applied.keys())
        .copied()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    mirror.sort();
    // Com work item, e cada ancestral (com limite, contra ciclo no dado).
    let mut keep = HashSet::new();
    for &n in &input.work_items {
        let mut cur = Some(n);
        let mut depth = 0;
        while let Some(c) = cur.filter(|_| depth < 16) {
            if !keep.insert(c) {
                break;
            }
            cur = row(c).and_then(|r| r.parent_number);
            depth += 1;
        }
    }
    let (kept, removed): (Vec<i64>, Vec<i64>) = mirror
        .iter()
        .copied()
        .filter(|n| !inside.contains(n))
        .partition(|n| keep.contains(n));
    if !filter_changed && removed.len() as f64 > mirror.len() as f64 * PRUNE_MAX_SHARE {
        tracing::warn!(
            "{tracker}: {slug} a poda tiraria {} de {} issue(s) do espelho com o filtro igual \
             ao do último ciclo; provável listagem incompleta, sem poda",
            removed.len(),
            mirror.len()
        );
        return None;
    }
    Some(Pruned { removed, kept })
}

/// Linhas de um lote. Pai que ganhou filha (sub-task nova numa Story, que
/// não muda o `updated` dela) vira épico, como a issue com sub-issues no
/// GitHub; como a filha e o pai podem vir em lotes diferentes, o ciclo
/// guarda os pais já vistos (`parents`) e o que já gravou (`applied`).
fn batch_rows(
    views: Vec<serde_json::Value>,
    jira: &JiraConfig,
    url: &str,
    input: &TrackerInput,
    applied: &mut HashMap<i64, IssueRow>,
    parents: &mut HashSet<i64>,
) -> Vec<IssueRow> {
    let rows = views.iter().filter_map(|v| issue_row(v, jira, url));
    link_batch(rows, input, applied, parents)
}

/// As linhas de um lote, de qualquer rastreador, com os pais marcados
/// ([`batch_rows`]).
pub(crate) fn link_batch(
    read: impl IntoIterator<Item = IssueRow>,
    input: &TrackerInput,
    applied: &mut HashMap<i64, IssueRow>,
    parents: &mut HashSet<i64>,
) -> Vec<IssueRow> {
    let mut rows: BTreeMap<i64, IssueRow> = BTreeMap::new();
    for r in read {
        rows.insert(r.gh_number, r);
    }
    parents.extend(rows.values().filter_map(|r| r.parent_number));
    for r in rows.values_mut() {
        if parents.contains(&r.gh_number) {
            r.has_sub_issues = true;
        }
    }
    let outside: Vec<i64> = rows
        .values()
        .filter_map(|r| r.parent_number)
        .filter(|p| !rows.contains_key(p))
        .collect();
    for p in outside {
        let known = applied.get(&p).or_else(|| input.cached.get(&p));
        if let Some(c) = known.filter(|c| !c.has_sub_issues) {
            let mut c = c.clone();
            c.has_sub_issues = true;
            rows.insert(p, c);
        }
    }
    let rows: Vec<IssueRow> = rows.into_values().collect();
    applied.extend(rows.iter().map(|r| (r.gh_number, r.clone())));
    rows
}

/// Aviso do ciclo concluído com issues não lidas (vai no `last_error`).
fn failed_warning(failed: &[(String, String)]) -> Option<String> {
    let (_, first) = failed.first()?;
    let mut keys: Vec<&str> = failed
        .iter()
        .take(FAILED_SHOWN)
        .map(|(k, _)| k.as_str())
        .collect();
    if failed.len() > FAILED_SHOWN {
        keys.push("…");
    }
    Some(format!(
        "{} issue(s) não lidas, a ler de novo no próximo ciclo: {} ({first})",
        failed.len(),
        keys.join(", ")
    ))
}

/// MRs da branch de cada work item observado (§7.2): `glab mr list -s
/// <branch>`, só os da própria branch (o filtro do GitLab é exato, e a
/// conferência fica por garantia). A primeira falha derruba o ciclo.
fn fetch_mrs(
    cli: &Glab,
    token: &Secret,
    project: &Project,
    gl: &GitlabConfig,
    input: &TrackerInput,
) -> std::result::Result<Vec<PrRow>, CycleError> {
    let path = project_path(project, gl);
    let mut out = Vec::new();
    for (wi, branch) in &input.watched {
        let mrs = cli
            .merge_requests(token, &path, branch)
            .map_err(|e| e.to_string())?;
        out.extend(
            mrs.iter()
                .filter_map(|v| mr_row(v, *wi))
                .filter(|r| r.head == *branch),
        );
    }
    Ok(out)
}

/// Checks do head dos MRs abertos (#134): os jobs do pipeline mais novo do
/// SHA do MR, como os check runs do GitHub. O MR com o mesmo SHA e todos os
/// checks concluídos com sucesso não é relido; o que falhou é relido (o job
/// pode ser reexecutado no mesmo commit, e o GitLab não tem ETag aqui). Só
/// vai em `updates` o que mudou desde o gravado, para não regravar nem
/// subir ao hub o mesmo MR a cada ciclo (pipeline rodando ou MR sem
/// pipeline). A falha num MR não derruba o ciclo (fica o que estava
/// gravado). Os MRs que não estão em `open` perdem os checks no
/// `apply_github`.
fn fetch_mr_checks(
    cli: &Glab,
    token: &Secret,
    path: &str,
    prs: &[PrRow],
    prev: &HashMap<i64, PrChecks>,
) -> PrChecksSnapshot {
    let mut out = PrChecksSnapshot::default();
    for pr in prs.iter().filter(|p| p.state == PrState::Open) {
        out.open.push(pr.number);
        let Some(sha) = pr.head_sha.as_deref() else {
            continue;
        };
        let same_head = prev.get(&pr.number).filter(|c| c.head_sha == sha);
        if same_head.is_some_and(|c| c.completed() && c.failed().next().is_none()) {
            continue;
        }
        match cli.mr_checks(token, path, pr.number, sha) {
            Ok(checks) if same_head.is_some_and(|c| c.checks == checks) => {}
            Ok(checks) => out.updates.push(PrChecksFetch {
                pr_number: pr.number,
                head: pr.head.clone(),
                base: pr.base.clone(),
                head_sha: sha.to_string(),
                runs: Some(ChecksRead { checks, etag: None }),
                statuses: Some(ChecksRead::default()),
            }),
            Err(e) => tracing::warn!("gitlab: {path}!{}: pipeline não lido: {e}", pr.number),
        }
    }
    out
}

/// Discussões e revisores dos MRs `targets` (#134), com o `web_url` de cada
/// MR (`urls`: o do espelho, que também tem os MRs dos work items que não
/// são mais observados). O nível de acesso de cada autor é consultado uma
/// vez por ciclo. A falha num MR só fica no log.
fn fetch_mr_reviews(
    cli: &Glab,
    token: &Secret,
    path: &str,
    targets: &[ReviewTarget],
    urls: &HashMap<i64, String>,
) -> Vec<PrReviews> {
    let mut cache = Associations::new();
    let mut out = Vec::new();
    for t in targets {
        let url = urls.get(&t.number).map(String::as_str).unwrap_or_default();
        match cli.mr_reviews(token, path, t.number, url, &mut cache) {
            Ok(r) => out.push(PrReviews {
                number: t.number,
                pr_updated_at: t.updated_at,
                threads: r.threads,
                changes_requested: r.changes_requested,
            }),
            Err(e) => tracing::warn!("gitlab: {path}!{}: discussões não lidas: {e}", t.number),
        }
    }
    out
}

/// Leitura de um lote: os itens lidos, os que falharam e o erro que
/// derruba o ciclo.
pub(crate) struct ReadOf<K, V, E> {
    pub(crate) ok: Vec<V>,
    pub(crate) failed: Vec<(K, E)>,
    pub(crate) fatal: Option<CycleError>,
}

impl<K, V, E> Default for ReadOf<K, V, E> {
    fn default() -> Self {
        ReadOf {
            ok: Vec::new(),
            failed: Vec::new(),
            fatal: None,
        }
    }
}

/// Leitura de um lote do Jira (`issue view`).
type Read = ReadOf<String, serde_json::Value, JiraError>;

/// O que a falha de leitura de um item faz com o ciclo ([`read_all`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Derruba o ciclo (credencial recusada, CLI sumida).
    Fatal,
    /// Falha do item, que conta nas falhas seguidas.
    Counted,
    /// Falha do item que não conta nas seguidas: o servidor respondeu
    /// (acesso negado ao item, #265).
    Uncounted,
    /// O item não existe mais: sai da leitura sem falha.
    Gone,
}

/// `read` de cada item, `VIEW_WORKERS` por vez. A falha de um item fica no
/// `failed` e a leitura segue; a falha [`Failure::Fatal`] ou
/// `MAX_FAILS_IN_A_ROW` falhas seguidas (`in_a_row`, que atravessa os
/// lotes) param o lote e derrubam o ciclo.
pub(crate) fn read_all<K, V, E>(
    items: &[K],
    in_a_row: &AtomicUsize,
    read: impl Fn(&K) -> std::result::Result<V, E> + Sync,
    failure: impl Fn(&E) -> Failure + Sync,
) -> ReadOf<K, V, E>
where
    K: Clone + std::fmt::Display + Send + Sync,
    V: Send,
    E: std::fmt::Display + Send,
{
    let next = AtomicUsize::new(0);
    let out = Mutex::new(ReadOf::default());
    let lock = || out.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::scope(|s| {
        for _ in 0..VIEW_WORKERS.min(items.len()) {
            s.spawn(|| loop {
                if lock().fatal.is_some() {
                    return;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(key) = items.get(i) else { return };
                let res = read(key);
                let mut r = lock();
                match res {
                    Ok(v) => {
                        in_a_row.store(0, Ordering::Relaxed);
                        r.ok.push(v);
                    }
                    Err(e) => match failure(&e) {
                        Failure::Gone => in_a_row.store(0, Ordering::Relaxed),
                        Failure::Uncounted => r.failed.push((key.clone(), e)),
                        kind => {
                            let n = in_a_row.fetch_add(1, Ordering::Relaxed) + 1;
                            let fatal = match kind {
                                Failure::Fatal => Some(e.to_string()),
                                _ if n >= MAX_FAILS_IN_A_ROW => Some(format!(
                                    "{n} leituras de issue seguidas falharam (a última, {key}: {e})"
                                )),
                                _ => None,
                            };
                            if r.fatal.is_none() {
                                r.fatal = fatal;
                            }
                            r.failed.push((key.clone(), e));
                        }
                    },
                }
            });
        }
    });
    out.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// `issue view --raw` de cada chave ([`read_all`]). Senha recusada,
/// jira-cli sumido e configuração ausente derrubam o ciclo. O 403 (a senha
/// vale, mas não vê a issue) é só falha da chave e nem conta nas seguidas:
/// o Jira respondeu (#265).
fn view_all(cli: &JiraCli, token: &Secret, keys: &[String], in_a_row: &AtomicUsize) -> Read {
    read_all(
        keys,
        in_a_row,
        |key| cli.view(token, key),
        |e| match e {
            JiraError::Forbidden(_) => Failure::Uncounted,
            JiraError::Unauthorized | JiraError::NotFound(_) | JiraError::ConfigMissing(_) => {
                Failure::Fatal
            }
            _ => Failure::Counted,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_core::{default_type_map, ForgeConfig, TrackerConfig, WorkItemKind};
    use ct_jira::fake::{api_issue, FakeJira, FAKE_SERVER};
    use ct_ledger::SyncChange;
    use ct_sessions::test_support::{FakeClaude, TestEnv};
    use serde_json::Value;

    const SENHA: &str = "senha-de-teste";

    struct Jira {
        env: TestEnv,
        fake: FakeJira,
        sync: JiraGitlabSync,
    }

    /// Id da conexão do Jira e da do GitLab do projeto nos testes.
    const JIRA_CONN: i64 = 7;
    const GITLAB_CONN: i64 = 8;

    /// O cadastro Jira do projeto e a conexão que ele referencia (#277),
    /// como os testes os editam: `url`, `credential_cmd` e `config_file`
    /// são da conexão; o resto, do projeto (pelo `Deref`).
    #[derive(Clone)]
    struct Cadastro {
        cfg: JiraConfig,
        url: String,
        credential_cmd: String,
        config_file: String,
    }

    impl std::ops::Deref for Cadastro {
        type Target = JiraConfig;
        fn deref(&self) -> &JiraConfig {
            &self.cfg
        }
    }

    impl std::ops::DerefMut for Cadastro {
        fn deref_mut(&mut self) -> &mut JiraConfig {
            &mut self.cfg
        }
    }

    impl Cadastro {
        fn tracker(&self) -> TrackerConfig {
            TrackerConfig::Jira(JiraConfig {
                connection: Some(JIRA_CONN),
                ..self.cfg.clone()
            })
        }

        fn connection(&self) -> ct_core::provider::Connection {
            ct_core::provider::Connection {
                options: json!({ "config_file": self.config_file }),
                ..conexao(
                    JIRA_CONN,
                    ct_core::provider::ProviderKind::Jira,
                    &self.url,
                    CredentialSource::Command {
                        cmd: self.credential_cmd.clone(),
                    },
                )
            }
        }
    }

    fn jira_config(fake: &FakeJira) -> Cadastro {
        Cadastro {
            cfg: JiraConfig {
                connection: Some(JIRA_CONN),
                project_key: "PROJ".into(),
                jql: String::new(),
                active_sprint_only: false,
                max_issues: ct_core::MAX_ISSUES_CEILING,
                epic_link_field: "customfield_10601".into(),
                epic_name_field: "customfield_10604".into(),
                sprint_field: String::new(),
                type_map: default_type_map(),
                extra_fields: Vec::new(),
            },
            url: FAKE_SERVER.into(),
            credential_cmd: format!("printf '{SENHA}\\n'"),
            config_file: fake.config_file().display().to_string(),
        }
    }

    /// O projeto do `TestEnv` vira Jira (+ GitHub) pelo pull do hub, e o
    /// ambiente recebe a conexão do Jira; `sync` = este é o ambiente de
    /// sync.
    fn assign(env: &TestEnv, jira: Cadastro, sync: bool, rev: i64) {
        env.assign_provider(
            jira.tracker(),
            ForgeConfig::Github(Default::default()),
            sync,
            rev,
        );
        env.cfg
            .credentials
            .set_connections(vec![jira.connection()], Default::default());
    }

    /// Troca a fonte da conexão `kind` em uso no ambiente; as outras ficam.
    fn set_source(env: &TestEnv, kind: ct_core::provider::ProviderKind, source: CredentialSource) {
        let (mut conns, overrides) = env.cfg.credentials.connections();
        for c in conns.iter_mut().filter(|c| c.kind == kind) {
            c.credential = source.clone();
        }
        env.cfg.credentials.set_connections(conns, overrides);
    }

    fn setup_with(sync: bool, edit: impl FnOnce(&mut Cadastro, &mut TrackerSyncConfig)) -> Jira {
        let env = TestEnv::new(FakeClaude::exit(0));
        let fake = FakeJira::new(env.tmp.path(), SENHA);
        let mut jira = jira_config(&fake);
        let mut cfg = TrackerSyncConfig::new(fake.bin().to_str().unwrap());
        edit(&mut jira, &mut cfg);
        assign(&env, jira, sync, 1);
        let sync = JiraGitlabSync::new(env.sessions.sync_handle(), cfg);
        Jira { env, fake, sync }
    }

    fn setup(sync: bool) -> Jira {
        setup_with(sync, |_, _| {})
    }

    /// Épico (pelo tipo), Story com Epic Link e sub-task, e uma issue
    /// avulsa; todos abertos.
    fn arvore() -> Vec<Value> {
        let epico = api_issue("PROJ-1", "Épico", "new");
        let mut story = api_issue("PROJ-2", "História", "indeterminate");
        story["fields"]["customfield_10601"] = "PROJ-1".into();
        story["fields"]["subtasks"] = serde_json::json!([{ "key": "PROJ-3" }]);
        let mut sub = api_issue("PROJ-3", "Sub-tarefa", "new");
        sub["fields"]["issuetype"]["subtask"] = true.into();
        sub["fields"]["parent"] = serde_json::json!({ "key": "PROJ-2" });
        let avulsa = api_issue("PROJ-4", "Tarefa", "new");
        vec![epico, story, sub, avulsa]
    }

    fn outbox_kinds(env: &TestEnv) -> Vec<String> {
        env.sessions
            .ledger()
            .outbox_pending(1000)
            .unwrap()
            .iter()
            .map(|e| e.change.kind().to_string())
            .collect()
    }

    fn error_of(env: &TestEnv) -> String {
        env.sessions.ledger().sync_states().unwrap()[0]
            .last_error
            .clone()
            .unwrap_or_default()
    }

    #[test]
    fn epico_issue_e_sub_task_aparecem_na_arvore() {
        let j = setup(false);
        j.fake.set_issues(&arvore());
        let r = j.sync.sync_all().unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].ok, "{r:?}");
        assert_eq!(r[0].issues, 4);

        let tree = j
            .env
            .sessions
            .ledger()
            .project_tree(j.env.project_id)
            .unwrap();
        let roots: Vec<i64> = tree.roots.iter().map(|n| n.issue.gh_number).collect();
        assert_eq!(roots, vec![1, 4]);
        let epico = &tree.roots[0];
        assert!(epico.issue.has_sub_issues);
        assert_eq!(epico.issue.url, format!("{FAKE_SERVER}/browse/PROJ-1"));
        assert_eq!(epico.children.len(), 1);
        let story = &epico.children[0];
        assert_eq!(story.issue.gh_number, 2);
        assert!(story.issue.has_sub_issues, "Story com sub-task vira épico");
        assert_eq!(story.children[0].issue.gh_number, 3);
        assert!(tree.sync.unwrap().last_ok_at.is_some());
    }

    /// #143: a issue fora do espelho é lida direto no Jira e gravada no
    /// cache, com o Epic Link; já no cache, o Jira não é chamado.
    #[test]
    fn issue_fora_do_espelho_vem_do_jira_com_o_epico() {
        let j = setup(false);
        let mut story = api_issue("PROJ-2", "História", "new");
        story["fields"]["customfield_10601"] = "PROJ-1".into();
        j.fake.set_view(&story);
        let row = j.sync.fetch_issue(j.env.project_id, 2).unwrap().unwrap();
        assert_eq!(row.parent_number, Some(1));
        assert_eq!(j.fake.viewed(), vec!["PROJ-2"]);
        let l = j.env.sessions.ledger();
        assert_eq!(
            l.get_issue(j.env.project_id, 2)
                .unwrap()
                .unwrap()
                .parent_number,
            Some(1)
        );
        let wi = l
            .ensure_work_item(j.env.project_id, 2, WorkItemKind::Issue)
            .unwrap();
        assert_eq!(l.rules_epic(&wi).unwrap(), Some(1));
        drop(l);
        j.fake.clear_calls();
        assert!(j.sync.fetch_issue(j.env.project_id, 2).unwrap().is_some());
        assert!(j.fake.viewed().is_empty(), "do cache, sem chamar o Jira");
    }

    /// #143: o comando do cadastro não serve neste ambiente; o do
    /// `[credentials]` vale no sync e na leitura direta, e a prontidão diz
    /// que a credencial veio do ambiente.
    #[test]
    fn credencial_do_ambiente_vence_a_do_cadastro() {
        let j = setup_with(false, |jira, _| {
            jira.credential_cmd = "/caminho/que/nao/existe/pass show jira".into();
        });
        j.fake.set_issues(&arvore());
        let r = &j.sync.sync_all().unwrap()[0];
        assert!(!r.ok, "com o comando do cadastro, falha");
        let p = j
            .env
            .sessions
            .ledger()
            .get_project(j.env.project_id)
            .unwrap();
        j.env.cfg.credentials.replace(ct_core::CredentialOverrides(
            [(
                format!("{}/{}", p.gh_owner, p.gh_repo),
                ct_core::CredentialOverride {
                    tracker_cmd: format!("printf '{SENHA}\\n'"),
                    forge_cmd: String::new(),
                },
            )]
            .into(),
        ));
        let r = &j.sync.sync_all().unwrap()[0];
        assert!(r.ok, "{r:?}");
        let ready = j.sync.readiness();
        assert!(ready[0].jira.credential_ok && ready[0].jira.credential_from_env);
        // O cadastro no ledger continua só com a conexão, e a conexão com o
        // comando do hub.
        let p = j
            .env
            .sessions
            .ledger()
            .get_project(j.env.project_id)
            .unwrap();
        assert_eq!(p.tracker.jira().unwrap().connection, Some(JIRA_CONN));
        assert_eq!(
            j.env.cfg.credentials.connections().0[0].credential,
            CredentialSource::Command {
                cmd: "/caminho/que/nao/existe/pass show jira".into()
            }
        );
    }

    /// Conexão do hub como a que o pull grava (#274).
    fn conexao(
        id: i64,
        kind: ct_core::provider::ProviderKind,
        endpoint: &str,
        credential: CredentialSource,
    ) -> ct_core::provider::Connection {
        ct_core::provider::Connection {
            id,
            name: format!("{kind}-acme"),
            kind,
            endpoint: endpoint.into(),
            credential,
            options: json!({}),
            created_at: 0,
            updated_at: 0,
        }
    }

    /// Critério de aceite da #274: conexão Jira com `Secret` funciona no
    /// sync, sem token no ambiente do processo. O valor vem do cache de
    /// secrets do ambiente, e a entrada do projeto sobrepõe a global (#279).
    #[test]
    fn conexao_jira_com_secret_funciona_no_sync() {
        let j = setup(false);
        j.fake.set_issues(&arvore());
        set_source(
            &j.env,
            ct_core::provider::ProviderKind::Jira,
            CredentialSource::Secret {
                name: "JIRA_TOKEN_ACME".into(),
            },
        );
        // Sem o secret no cache: falha, citando o nome, nunca um valor.
        let r = &j.sync.sync_all().unwrap()[0];
        assert!(!r.ok, "{r:?}");
        let e = r.error.clone().unwrap_or_default();
        assert!(e.contains("JIRA_TOKEN_ACME"), "{e}");

        j.env.write_secrets_cache(&[
            (None, "JIRA_TOKEN_ACME", "valor-global-errado"),
            (Some("deep-ion-ai/demo"), "JIRA_TOKEN_ACME", SENHA),
        ]);
        let r = &j.sync.sync_all().unwrap()[0];
        assert!(r.ok, "{r:?}");
        let ready = &j.sync.readiness()[0].jira;
        assert!(
            ready.credential_ok && !ready.credential_from_env,
            "{ready:?}"
        );
        // O token chegou ao jira-cli só pelo ambiente do processo dele.
        for c in j.fake.calls() {
            assert!(!c.contains(SENHA), "senha no argv: {c}");
            if !c.starts_with("jira\tversion\t") {
                assert!(c.contains("token=senha-ok"), "{c}");
            }
        }
        // A sessão aberta depois mascara o token que o sync resolveu.
        let p = j
            .env
            .sessions
            .ledger()
            .get_project(j.env.project_id)
            .unwrap();
        let m = j.env.sessions.connection_mask(&p);
        assert_eq!(m.pty.apply(SENHA.as_bytes()), b"***CONEXAO_TOKEN***");
    }

    /// Conexão GitLab com `File` no sync (#274): o token é a primeira linha
    /// não vazia do arquivo, sem espaços nas pontas.
    #[test]
    fn conexao_gitlab_com_arquivo_funciona_no_sync() {
        let g = setup_gitlab(true, |gl| gl.credential_cmd = String::new());
        let arquivo = g.j.env.tmp.path().join("gitlab token");
        std::fs::write(&arquivo, format!("\n  {TOKEN}  \nresto\n")).unwrap();
        set_source(
            &g.j.env,
            ct_core::provider::ProviderKind::Gitlab,
            CredentialSource::File {
                path: arquivo.display().to_string(),
            },
        );
        g.work_item();
        g.mr("opened");
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        let gr = &g.j.sync.readiness()[0].gitlab;
        assert!(gr.credential_ok && gr.api_ok, "{gr:?}");
        let p =
            g.j.env
                .sessions
                .ledger()
                .get_project(g.j.env.project_id)
                .unwrap();
        let m = g.j.env.sessions.connection_mask(&p);
        assert_eq!(m.pty.apply(TOKEN.as_bytes()), b"***CONEXAO_TOKEN***");
    }

    /// "Ver issue" (#434): a descrição vem crua do `issue view`, sem passar
    /// pelo espelho nem pelo outbox; issue sem descrição e senha recusada.
    #[test]
    fn descricao_da_issue_vem_do_view_sem_gravar() {
        let j = setup(true);
        let mut i = api_issue("PROJ-7", "Tarefa", "new");
        i["fields"]["summary"] = "Corrigir login".into();
        i["fields"]["description"] = "h2. Contexto\n*a*".into();
        j.fake.set_view(&i);
        let before = outbox_kinds(&j.env);
        let v = j.sync.issue_description(j.env.project_id, 7).unwrap();
        assert_eq!(v["title"], "Corrigir login");
        assert_eq!(v["description"], "h2. Contexto\n*a*");
        assert_eq!(v["url"], format!("{FAKE_SERVER}/browse/PROJ-7"));
        assert_eq!(j.fake.viewed(), vec!["PROJ-7"]);
        assert_eq!(outbox_kinds(&j.env), before, "nada vai ao outbox");
        let tree = j
            .env
            .sessions
            .ledger()
            .project_tree(j.env.project_id)
            .unwrap();
        assert!(tree.roots.is_empty(), "nada vai ao espelho");

        let mut sem = api_issue("PROJ-8", "Tarefa", "new");
        sem["fields"]["description"] = Value::Null;
        j.fake.set_view(&sem);
        let v = j.sync.issue_description(j.env.project_id, 8).unwrap();
        assert_eq!(v["description"], Value::Null);

        j.fake.fail_view_401("PROJ-7", true);
        let e = j.sync.issue_description(j.env.project_id, 7).unwrap_err();
        assert!(e.to_string().contains("PROJ-7"), "{e}");
        assert!(!e.to_string().contains(SENHA), "{e}");
    }

    #[test]
    fn issue_que_vai_para_done_e_fechada() {
        let j = setup(false);
        let mut issues = arvore();
        j.fake.set_issues(&issues);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let wi = j
            .env
            .sessions
            .ledger()
            .ensure_work_item(j.env.project_id, 4, WorkItemKind::Issue)
            .unwrap();

        // "Concluído" (categoria done), com `updated` novo.
        issues[3] = api_issue("PROJ-4", "Tarefa", "done");
        issues[3]["fields"]["updated"] = "2026-10-28T11:00:00.000-0300".into();
        j.fake.set_issues(&issues);
        j.fake.clear_calls();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(j.fake.viewed(), vec!["PROJ-4"], "só a que mudou é relida");

        let l = j.env.sessions.ledger();
        assert_eq!(
            l.get_issue(j.env.project_id, 4).unwrap().unwrap().state,
            "closed"
        );
        let closed = l
            .list_events(wi.id, 50)
            .unwrap()
            .iter()
            .filter(|e| e.kind == "issue_closed")
            .count();
        assert_eq!(closed, 1);
    }

    #[test]
    fn jira_cli_ausente_gera_erro_claro() {
        let j = setup_with(false, |_, c| c.jira_bin = "/nao/existe/jira".into());
        let r = j.sync.sync_all().unwrap();
        assert!(!r[0].ok);
        let msg = "jira-cli não encontrado (jira_bin = \"/nao/existe/jira\")";
        assert_eq!(r[0].error.as_deref(), Some(msg));
        assert_eq!(error_of(&j.env), msg);
        let rd = &j.sync.readiness()[0];
        assert_eq!(rd.jira.cli, None);
        assert_eq!(rd.jira.error.as_deref(), Some(msg));
        assert_eq!(
            (rd.owner.as_str(), rd.repo.as_str()),
            ("deep-ion-ai", "demo")
        );
    }

    #[test]
    fn configuracao_ausente_ou_de_outro_servidor() {
        let j = setup_with(false, |c, _| c.config_file = "/nao/existe.yml".into());
        assert!(!j.sync.sync_all().unwrap()[0].ok);
        assert!(error_of(&j.env).contains("configuração do jira-cli ausente em /nao/existe.yml"));
        assert!(!j.sync.readiness()[0].jira.config_present);

        let j = setup_with(false, |c, _| c.url = "https://outro.jira".into());
        assert!(!j.sync.sync_all().unwrap()[0].ok);
        assert!(error_of(&j.env).contains("não é a URL da conexão do Jira"));
        let rd = &j.sync.readiness()[0];
        assert!(rd.jira.config_present && !rd.jira.server_matches);
    }

    #[test]
    fn credencial_falhando_ou_travando_gera_erro_sem_vazar_a_senha() {
        // A saída do comando tem a senha, mas o comando não (o texto do
        // comando é do cadastro e aparece na instrução).
        let j = setup_with(false, |c, _| {
            c.credential_cmd = "printf 'senha-%s\\n' de-teste; exit 2".into()
        });
        j.fake.set_issues(&arvore());
        let r = j.sync.sync_all().unwrap();
        let msg = r[0].error.clone().unwrap();
        assert!(
            msg.contains("falhou (saída 2)") && msg.contains("gpg-agent"),
            "{msg}"
        );
        assert!(!msg.contains(SENHA));
        assert!(!j.sync.readiness()[0].jira.credential_ok);
        assert!(
            j.fake.calls().iter().all(|c| !c.contains("\tissue\t")),
            "sem senha, o Jira nem é chamado"
        );
        assert!(j
            .env
            .sessions
            .ledger()
            .list_issues(j.env.project_id)
            .unwrap()
            .is_empty());

        let j = setup_with(false, |c, s| {
            c.credential_cmd = "sleep 30".into();
            s.credential_deadline = Duration::from_millis(300);
        });
        let start = std::time::Instant::now();
        let msg = j.sync.sync_all().unwrap()[0].error.clone().unwrap();
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(
            msg.contains("não respondeu") && msg.contains("pinentry"),
            "{msg}"
        );
    }

    #[test]
    fn senha_recusada_e_jira_fora_do_ar() {
        let j = setup(false);
        j.fake.set_issues(&arvore());
        j.fake.fail_401(true);
        let r = j.sync.sync_all().unwrap();
        assert_eq!(
            r[0].error.as_deref(),
            Some("o Jira recusou a credencial (401)")
        );
        let rd = &j.sync.readiness()[0];
        assert!(rd.jira.credential_ok && rd.jira.server_version.is_none());

        // Prazo do jira-cli estourado.
        j.fake.fail_401(false);
        j.fake.set_sleep(Some(5));
        let s = JiraGitlabSync::new(
            j.env.sessions.sync_handle(),
            TrackerSyncConfig {
                view_deadline: Duration::from_millis(300),
                ..TrackerSyncConfig::new(j.fake.bin().to_str().unwrap())
            },
        );
        let msg = s.sync_all().unwrap()[0].error.clone().unwrap();
        assert!(msg.contains("não respondeu"), "{msg}");
        assert!(j
            .env
            .sessions
            .ledger()
            .list_issues(j.env.project_id)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn token_chega_ao_jira_cli_so_pelo_ambiente() {
        let j = setup(false);
        j.fake.set_issues(&arvore());
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let calls = j.fake.calls();
        assert!(calls.iter().any(|c| c.contains("\tissue\tview\t")));
        for c in &calls {
            assert!(!c.contains(SENHA), "senha no argv: {c}");
            let expected = if c.starts_with("jira\tversion\t") {
                "token=ausente"
            } else {
                "token=senha-ok"
            };
            assert!(c.contains(expected), "{c}");
            assert!(c.contains(&format!("config={}", j.fake.config_file().display())));
        }
        // Nem no estado do sync, nem nos avisos, nem na prontidão.
        let notices = format!("{:?}", j.env.notices());
        let readiness = format!("{:?}", j.sync.readiness());
        assert!(!notices.contains(SENHA) && !readiness.contains(SENHA));
    }

    #[test]
    fn prontidao_completa() {
        let j = setup(false);
        j.fake.set_issues(&arvore());
        assert!(j.sync.readiness().is_empty(), "antes do primeiro ciclo");
        j.sync.sync_all().unwrap();
        let rd = j.sync.readiness();
        assert_eq!(rd.len(), 1);
        let jr = &rd[0].jira;
        assert_eq!(jr.cli.as_deref(), Some("1.7.0"));
        assert!(jr.config_present && jr.server_matches && jr.credential_ok && jr.me_ok);
        // A saída do `jira me` é o "eu" do projeto (#149), também no
        // `sync_state` local.
        assert_eq!(jr.me.as_deref(), Some("usuario"));
        assert_eq!(
            j.env
                .sessions
                .ledger()
                .sync_state(j.env.project_id)
                .unwrap()
                .unwrap()
                .me
                .as_deref(),
            Some("usuario")
        );
        assert_eq!(jr.server_version.as_deref(), Some("8.5.2"));
        assert_eq!(jr.error, None);
        assert!(
            jr.custom_fields.is_empty(),
            "configuração sem issue.fields.custom"
        );
        assert!(rd[0].checked_at > 0);

        // Com o catálogo do `jira init`, a prontidão o publica.
        let cfg = j.fake.config_file();
        let mut text = std::fs::read_to_string(&cfg).unwrap();
        text.push_str(concat!(
            "issue:\n",
            "    fields:\n",
            "        custom:\n",
            "            - name: Responsável pela implementação\n",
            "              key: customfield_10099\n",
            "              schema:\n",
            "                datatype: user\n",
        ));
        std::fs::write(&cfg, text).unwrap();
        j.sync.sync_all().unwrap();
        let jr = &j.sync.readiness()[0].jira;
        assert_eq!(jr.custom_fields.len(), 1);
        assert_eq!(
            (
                jr.custom_fields[0].id.as_str(),
                jr.custom_fields[0].datatype.as_str()
            ),
            ("customfield_10099", "user")
        );

        // `jira me` falhando fica anotado, sem parar o ciclo.
        j.fake.fail_me(true);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let jr = &j.sync.readiness()[0].jira;
        assert!(!jr.me_ok && jr.error.as_deref().unwrap().starts_with("jira me:"));
        assert_eq!(jr.me, None);
    }

    #[test]
    fn leitura_incremental_pede_o_filtro_por_updated() {
        let j = setup_with(false, |c, _| c.jql = "labels = fonetica".into());
        j.fake.set_issues(&arvore());
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?} {:?}", j.fake.calls());
        assert_eq!(
            j.fake.list_filters(),
            vec!["(labels = fonetica) AND (statusCategory != 3 OR updated >= -30d)"]
        );
        assert_eq!(j.fake.viewed().len(), 4);

        j.fake.clear_calls();
        j.sync.sync_all().unwrap();
        let f = j.fake.list_filters();
        assert_eq!(f.len(), 1);
        // Logo depois do sucesso: 0 a 1 min + 5 de folga.
        assert!(
            f[0] == "(labels = fonetica) AND updated >= -5m"
                || f[0] == "(labels = fonetica) AND updated >= -6m",
            "{f:?}"
        );
        assert!(j.fake.viewed().is_empty(), "nada mudou: nenhuma releitura");

        // A marca da reconciliação fica no `gh_etag`.
        let mark = j
            .env
            .sessions
            .ledger()
            .etag(&full_mark_key("deep-ion-ai", "demo"))
            .unwrap()
            .unwrap();
        assert!(mark.contains("labels = fonetica"));
    }

    #[test]
    fn mudar_o_mapa_de_tipos_forca_a_reconciliacao() {
        let j = setup(false);
        j.fake.set_issues(&arvore());
        j.sync.sync_all().unwrap();
        let mut cfg = jira_config(&j.fake);
        cfg.type_map
            .insert("Tarefa".into(), ct_core::JiraTypeRole::Chore);
        assign(&j.env, cfg, false, 2);
        j.fake.clear_calls();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert!(j.fake.list_filters()[0].contains("statusCategory != 3"));
        assert_eq!(j.fake.viewed().len(), 4, "relê tudo com o mapa novo");
        let l = j.env.sessions.ledger();
        assert_eq!(
            l.get_issue(j.env.project_id, 4).unwrap().unwrap().labels,
            vec!["chore"]
        );
    }

    /// Incluir um campo do projeto relê todas as issues (o `updated` não
    /// mudou) e o campo aparece no `meta` com o rótulo cadastrado.
    #[test]
    fn mudar_os_campos_do_projeto_rele_todas_as_issues() {
        let j = setup(false);
        let mut issues = arvore();
        issues[3]["fields"]["customfield_10099"] =
            serde_json::json!({ "name": "dev", "displayName": "Quem Implementa" });
        j.fake.set_issues(&issues);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        {
            let l = j.env.sessions.ledger();
            let i = l.get_issue(j.env.project_id, 4).unwrap().unwrap();
            assert!(i.meta.iter().all(|m| m.field != "customfield_10099"));
        }
        let mut cfg = jira_config(&j.fake);
        cfg.extra_fields = vec![ct_core::JiraExtraField {
            id: "customfield_10099".into(),
            label: "Responsável pela implementação".into(),
        }];
        assign(&j.env, cfg, false, 2);
        j.fake.clear_calls();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(j.fake.viewed().len(), 4, "relê tudo com os campos novos");
        let l = j.env.sessions.ledger();
        let i = l.get_issue(j.env.project_id, 4).unwrap().unwrap();
        let last = i.meta.last().unwrap();
        assert_eq!(
            (
                last.field.as_str(),
                last.label.as_str(),
                last.value.as_str()
            ),
            (
                "customfield_10099",
                "Responsável pela implementação",
                "Quem Implementa"
            )
        );
        drop(l);
        j.fake.clear_calls();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert!(j.fake.viewed().is_empty(), "{:?}", j.fake.viewed());
    }

    #[test]
    fn chave_de_outro_projeto_e_ignore_saem_do_espelho() {
        let j = setup(false);
        let mut issues = arvore();
        issues.push(api_issue("OUTRO-9", "Tarefa", "new"));
        let mut cfg = jira_config(&j.fake);
        cfg.type_map
            .insert("Tarefa".into(), ct_core::JiraTypeRole::Ignore);
        assign(&j.env, cfg, false, 2);
        j.fake.set_issues(&issues);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert!(!j.fake.viewed().contains(&"OUTRO-9".to_string()));
        let numbers: Vec<i64> = j
            .env
            .sessions
            .ledger()
            .list_issues(j.env.project_id)
            .unwrap()
            .iter()
            .map(|i| i.gh_number)
            .collect();
        assert_eq!(numbers, vec![1, 2, 3]);
    }

    #[test]
    fn so_o_ambiente_de_sync_enfileira_o_espelho() {
        let j = setup(false);
        j.fake.set_issues(&arvore());
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let kinds = outbox_kinds(&j.env);
        assert!(
            !kinds
                .iter()
                .any(|k| k == "issue_mirror" || k == "tracker_status"),
            "{kinds:?}"
        );

        let j = setup(true);
        j.fake.set_issues(&arvore());
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let out = j.env.sessions.ledger().outbox_pending(1000).unwrap();
        let mirrored = out
            .iter()
            .filter(|e| matches!(e.change, SyncChange::IssueMirror(_)))
            .count();
        assert_eq!(mirrored, 4);
        let st: Vec<_> = out
            .iter()
            .filter_map(|e| match &e.change {
                SyncChange::TrackerStatus(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(st.len(), 1);
        assert!(st[0].last_ok_at.is_some() && st[0].last_error.is_none());
        assert_eq!(
            st[0].readiness.jira.server_version.as_deref(),
            Some("8.5.2")
        );

        // Ciclo sem mudança: nenhum `issue_mirror` novo; o status vai sempre,
        // também com erro.
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        j.fake.fail_401(true);
        assert!(!j.sync.sync_all().unwrap()[0].ok);
        let out = j.env.sessions.ledger().outbox_pending(1000).unwrap();
        assert_eq!(out.len(), 1, "{out:?}");
        let SyncChange::TrackerStatus(t) = &out[0].change else {
            panic!("{out:?}");
        };
        assert_eq!(
            t.last_error.as_deref(),
            Some("o Jira recusou a credencial (401)")
        );
        assert!(t.last_ok_at.is_some(), "o último sucesso continua");
    }

    #[test]
    fn projeto_github_nao_e_deste_laco() {
        let env = TestEnv::new(FakeClaude::exit(0));
        let fake = FakeJira::new(env.tmp.path(), SENHA);
        let sync = JiraGitlabSync::new(
            env.sessions.sync_handle(),
            TrackerSyncConfig::new(fake.bin().to_str().unwrap()),
        );
        assert!(!sync.handles(env.project_id));
        assert!(sync.sync_all().unwrap().is_empty());
        assert!(fake.calls().is_empty());
        let r = sync.sync_project(env.project_id).unwrap();
        assert!(!r.ok && r.error.as_deref().unwrap().contains("sem rastreador Jira"));
    }

    /// `n` tarefas abertas, `PROJ-1` a `PROJ-<n>`.
    fn tarefas(n: i64) -> Vec<Value> {
        (1..=n)
            .map(|i| api_issue(&format!("PROJ-{i}"), "Tarefa", "new"))
            .collect()
    }

    fn numbers(env: &TestEnv) -> Vec<i64> {
        env.sessions
            .ledger()
            .list_issues(env.project_id)
            .unwrap()
            .iter()
            .map(|i| i.gh_number)
            .collect()
    }

    #[test]
    fn lotes_ficam_gravados_e_o_ciclo_interrompido_recomeca() {
        // Sem limite (sprint ativa): a listagem em ordem crescente.
        let j = setup_with(true, |jc, c| {
            jc.active_sprint_only = true;
            c.batch_size = 2;
        });
        j.fake.set_issues(&tarefas(5));
        // A senha passa a ser recusada no meio do ciclo: o 3º lote cai.
        j.fake.fail_view_401("PROJ-5", true);
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        let r = j.sync.sync_all().unwrap();
        assert!(!r[0].ok);
        assert_eq!(
            r[0].error.as_deref(),
            Some("o Jira recusou a credencial (401)")
        );
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4], "os dois lotes ficaram");
        let l = j.env.sessions.ledger();
        assert_eq!(
            l.sync_state(j.env.project_id).unwrap().unwrap().last_ok_at,
            None
        );
        assert_eq!(l.etag(&full_mark_key("deep-ion-ai", "demo")).unwrap(), None);
        // Os lotes subiram ao hub; o status final já sem progresso.
        let out = l.outbox_pending(1000).unwrap();
        let mirrored = out
            .iter()
            .filter(|e| matches!(e.change, SyncChange::IssueMirror(_)))
            .count();
        assert_eq!(mirrored, 4);
        let st: Vec<_> = out
            .iter()
            .filter_map(|e| match &e.change {
                SyncChange::TrackerStatus(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(st.len(), 1);
        assert_eq!(st[0].readiness.progress, None);
        drop(l);
        assert_eq!(j.sync.readiness()[0].progress, None);

        // O próximo ciclo é de novo a reconciliação e lê só o que faltou.
        j.fake.fail_view_401("PROJ-5", false);
        j.fake.clear_calls();
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok && r[0].error.is_none(), "{r:?}");
        assert!(j.fake.list_filters()[0].contains("statusCategory != 3"));
        assert_eq!(j.fake.viewed(), vec!["PROJ-5"]);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4, 5]);
        let l = j.env.sessions.ledger();
        assert!(l
            .etag(&full_mark_key("deep-ion-ai", "demo"))
            .unwrap()
            .is_some());
        assert!(l
            .sync_state(j.env.project_id)
            .unwrap()
            .unwrap()
            .last_ok_at
            .is_some());
    }

    #[test]
    fn leitura_entrega_lotes_com_o_progresso() {
        let j = setup(false);
        let mut issues = arvore();
        issues.push(api_issue("PROJ-5", "Tarefa", "new"));
        j.fake.set_issues(&issues);
        let (cfg, project, input) = {
            let l = j.env.sessions.ledger();
            let p = l.get_project(j.env.project_id).unwrap();
            let input = TrackerInput::load(&l, &p).unwrap();
            (p.tracker.jira().cloned().unwrap(), p, input)
        };
        let config_file = j.fake.config_file().display().to_string();
        let cli = JiraCli::new(j.fake.bin().to_str().unwrap(), &config_file);
        let mut calls: Vec<(Vec<i64>, usize, usize)> = Vec::new();
        let f = fetch(
            &cli,
            &Secret::new(SENHA),
            &cfg,
            FAKE_SERVER,
            &project,
            &input,
            now_ms(),
            2,
            &mut |rows: Vec<IssueRow>, done, total| {
                calls.push((rows.iter().map(|r| r.gh_number).collect(), done, total));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(f.total, 5);
        assert!(f.failed.is_empty());
        assert_eq!(calls[0], (vec![], 5, 0), "a listagem, sem total");
        assert_eq!(calls[1], (vec![], 0, 5), "o início, com o total");
        assert_eq!(
            calls.iter().map(|c| (c.1, c.2)).collect::<Vec<_>>(),
            vec![(5, 0), (0, 5), (2, 5), (4, 5), (5, 5)]
        );
        let mut lidas: Vec<i64> = calls.iter().flat_map(|c| c.0.clone()).collect();
        lidas.sort();
        assert_eq!(lidas, vec![1, 2, 3, 4, 5]);

        // O progresso vai já na prontidão e, no máximo a cada 30 s, no
        // outbox (só no ambiente de sync).
        let j = setup(true);
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        let base = TrackerReadiness {
            owner: "deep-ion-ai".into(),
            repo: "demo".into(),
            ..TrackerReadiness::default()
        };
        let p = |done| TrackerProgress {
            done,
            total: 10,
            started_at: 1,
        };
        let mut last = None;
        j.sync
            .progress(j.env.project_id, &base, p(0), &mut last)
            .unwrap();
        j.sync
            .progress(j.env.project_id, &base, p(4), &mut last)
            .unwrap();
        assert_eq!(j.sync.readiness()[0].progress, Some(p(4)));
        let out = j.env.sessions.ledger().outbox_pending(1000).unwrap();
        assert_eq!(out.len(), 1, "{out:?}");
        let SyncChange::TrackerStatus(t) = &out[0].change else {
            panic!("{out:?}");
        };
        assert_eq!(t.readiness.progress, Some(p(0)), "o segundo esperou");
    }

    #[test]
    fn falha_de_uma_issue_nao_derruba_o_ciclo_e_ela_e_lida_de_novo() {
        let j = setup(false);
        let issues = arvore();
        j.fake.set_issues(&issues);
        j.fake.remove_view("PROJ-4");
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        let w = r[0].error.clone().unwrap();
        assert!(
            w.starts_with("1 issue(s) não lidas") && w.contains("PROJ-4"),
            "{w}"
        );
        assert!(w.contains("404"), "{w}");
        assert_eq!(error_of(&j.env), w);
        assert_eq!(numbers(&j.env), vec![1, 2, 3]);
        let l = j.env.sessions.ledger();
        assert!(l
            .sync_state(j.env.project_id)
            .unwrap()
            .unwrap()
            .last_ok_at
            .is_some());
        assert_eq!(
            l.etag(&retry_key("deep-ion-ai", "demo"))
                .unwrap()
                .as_deref(),
            Some("PROJ-4")
        );
        drop(l);

        // Incremental: a issue nem aparece no recorte por `updated`, mas é
        // lida de novo pela lista das que faltaram.
        j.fake.set_issues(&issues[..3]);
        j.fake.set_view(&issues[3]);
        j.fake.clear_calls();
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok && r[0].error.is_none(), "{r:?}");
        assert!(j.fake.list_filters()[0].contains("updated >= -"));
        assert_eq!(j.fake.viewed(), vec!["PROJ-4"]);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4]);
        assert_eq!(error_of(&j.env), "");
        let l = j.env.sessions.ledger();
        assert_eq!(
            l.etag(&retry_key("deep-ion-ai", "demo"))
                .unwrap()
                .as_deref(),
            Some("")
        );
    }

    /// Critérios da #265: 403 numa issue (um nível de segurança que a senha
    /// não vê) é falha dela, sem derrubar o ciclo nem trocar o token em
    /// cache; 401 tira o token do cache, a chamada avulsa tenta uma vez com
    /// o token novo e, no ciclo, o próximo roda o comando de novo.
    #[test]
    fn acesso_negado_numa_issue_nao_derruba_o_ciclo_nem_o_cache() {
        let mut runs = std::path::PathBuf::new();
        let j = setup_with(false, |jc, _| {
            runs = std::path::Path::new(&jc.config_file).with_file_name("credencial-rodou");
            jc.credential_cmd = format!("echo x >> '{}'; printf '{SENHA}\\n'", runs.display());
        });
        let ran = || {
            std::fs::read_to_string(&runs)
                .map(|s| s.lines().count())
                .unwrap_or(0)
        };
        let pid = j.env.project_id;
        j.fake.set_issues(&arvore());
        j.fake.fail_view_403("PROJ-4", true);
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        let w = r[0].error.clone().unwrap();
        assert!(
            w.starts_with("1 issue(s) não lidas") && w.contains("PROJ-4") && w.contains("403"),
            "{w}"
        );
        assert!(!w.contains("recusou"), "{w}");
        assert_eq!(numbers(&j.env), vec![1, 2, 3]);
        assert!(j.sync.readiness()[0].jira.credential_ok);
        assert_eq!(ran(), 1);
        // O próximo ciclo lê a issue de novo, com o mesmo token.
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok && r[0].error.as_deref().unwrap_or("").contains("PROJ-4"));
        assert_eq!(ran(), 1);
        // Na chamada avulsa, o 403 também não refaz o token.
        j.fake.clear_calls();
        let e = j.sync.issue_description(pid, 4).unwrap_err().to_string();
        assert!(e.contains("PROJ-4") && e.contains("403"), "{e}");
        assert_eq!(j.fake.viewed(), vec!["PROJ-4"]);
        assert_eq!(ran(), 1);

        // 401 na chamada avulsa: o token sai do cache e ela tenta uma vez só.
        j.fake.fail_view_403("PROJ-4", false);
        j.fake.fail_view_401("PROJ-4", true);
        j.fake.clear_calls();
        let e = j.sync.issue_description(pid, 4).unwrap_err().to_string();
        assert!(e.contains("recusou a credencial (401)"), "{e}");
        assert_eq!(j.fake.viewed(), vec!["PROJ-4", "PROJ-4"]);
        assert_eq!(ran(), 2);
        // 401 no ciclo: o ciclo cai e o próximo resolve o token de novo.
        let r = j.sync.sync_all().unwrap();
        assert_eq!(
            r[0].error.as_deref(),
            Some("o Jira recusou a credencial (401)")
        );
        assert_eq!(ran(), 2);
        j.fake.fail_view_401("PROJ-4", false);
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok && r[0].error.is_none(), "{r:?}");
        assert_eq!(ran(), 3);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4]);
    }

    /// #268: no laço, a prontidão usa a senha em cache (#236) e diz que ela
    /// veio do cache; o `sync.now` tira a senha do cache e roda o comando,
    /// então o comando que quebrou depois do primeiro ciclo aparece como não
    /// pronto, com a dica do gpg-agent, e segue assim até ser consertado.
    #[test]
    fn comando_quebrado_aparece_na_prontidao_do_sync_now() {
        let mut runs = std::path::PathBuf::new();
        let mut broken = std::path::PathBuf::new();
        let j = setup_with(false, |jc, _| {
            let dir = std::path::Path::new(&jc.config_file).parent().unwrap();
            runs = dir.join("credencial-rodou");
            broken = dir.join("credencial-quebrada");
            jc.credential_cmd = format!(
                "echo x >> '{}'; if [ -f '{}' ]; then exit 2; fi; printf '{SENHA}\\n'",
                runs.display(),
                broken.display()
            );
        });
        let ran = || {
            std::fs::read_to_string(&runs)
                .map(|s| s.lines().count())
                .unwrap_or(0)
        };
        let pid = j.env.project_id;
        let jira = |s: &JiraGitlabSync| s.readiness()[0].jira.clone();
        j.fake.set_issues(&arvore());
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let r = jira(&j.sync);
        assert!(r.credential_ok && !r.credential_cached, "{r:?}");
        assert_eq!(ran(), 1);

        // O comando quebra (o cache do gpg-agent expirou, por exemplo): o
        // laço segue com a senha em cache e diz que ela veio de lá.
        std::fs::write(&broken, "").unwrap();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let r = jira(&j.sync);
        assert!(r.credential_ok && r.credential_cached, "{r:?}");
        assert_eq!(ran(), 1);

        // O `sync.now` roda o comando: não pronto, com a dica.
        let r = j.sync.sync_now(Some(pid)).unwrap();
        assert!(!r[0].ok);
        let msg = r[0].error.clone().unwrap();
        assert!(
            msg.contains("falhou (saída 2)") && msg.contains("gpg-agent"),
            "{msg}"
        );
        let r = jira(&j.sync);
        assert!(!r.credential_ok && !r.credential_cached, "{r:?}");
        assert_eq!(r.error.as_deref(), Some(msg.as_str()));
        assert_eq!(ran(), 2);
        // Sem senha no cache, o laço também mostra o comando quebrado.
        assert!(!j.sync.sync_all().unwrap()[0].ok);
        assert!(!jira(&j.sync).credential_ok);
        assert_eq!(ran(), 3);

        // Consertado: o próximo `sync.now` (de todos os projetos) volta a
        // ficar pronto.
        std::fs::remove_file(&broken).unwrap();
        assert!(j.sync.sync_now(None).unwrap()[0].ok);
        let r = jira(&j.sync);
        assert!(r.credential_ok && !r.credential_cached, "{r:?}");
        assert_eq!(ran(), 4);
    }

    #[test]
    fn pagina_da_listagem_falhando_e_pedida_de_novo() {
        let j = setup_with(false, |_, c| {
            c.list_deadline = Duration::from_secs(2);
            c.list_retry_waits = vec![Duration::from_millis(10); 2];
        });
        j.fake.set_issues(&tarefas(150));
        // A segunda página estoura o prazo uma vez e responde na seguinte.
        j.fake.flaky_page(1, 1, "sleep:6");
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok && r[0].error.is_none(), "{r:?}");
        assert_eq!((j.fake.page_calls(0), j.fake.page_calls(100)), (1, 2));
        assert_eq!(numbers(&j.env).len(), 150);

        // Três falhas seguidas na mesma página derrubam o ciclo.
        j.fake.clear_calls();
        j.fake.flaky_page(0, 3, "503");
        let r = j.sync.sync_all().unwrap();
        assert!(!r[0].ok);
        let e = r[0].error.clone().unwrap();
        assert!(e.contains("Jira fora do ar") && e.contains("503"), "{e}");
        assert_eq!(j.fake.page_calls(0), 3);
        assert!(j.fake.viewed().is_empty());
    }

    #[test]
    fn prazos_da_listagem_e_do_view_vem_da_configuracao() {
        let c = TrackerSyncConfig::new("jira")
            .with_jira_deadlines(Duration::from_secs(45), Duration::from_secs(300));
        assert_eq!(c.view_deadline, Duration::from_secs(45));
        assert_eq!(c.list_deadline, Duration::from_secs(300));
        assert_eq!(c.gitlab().cli_deadline, ct_gitlab::DEADLINE);
        let d = TrackerSyncConfig::new("jira");
        assert_eq!(
            (d.view_deadline, d.list_deadline),
            (DEADLINE, LIST_DEADLINE)
        );
        assert_eq!(d.list_retry_waits.len(), 2);
    }

    #[test]
    fn falhas_seguidas_derrubam_o_ciclo() {
        let j = setup(false);
        let issues = tarefas(MAX_FAILS_IN_A_ROW as i64 + 2);
        j.fake.set_issues(&issues);
        for v in &issues {
            j.fake.remove_view(v["key"].as_str().unwrap());
        }
        let r = j.sync.sync_all().unwrap();
        assert!(!r[0].ok);
        let e = r[0].error.clone().unwrap();
        assert!(e.contains("leituras de issue seguidas falharam"), "{e}");
        let l = j.env.sessions.ledger();
        assert_eq!(
            l.sync_state(j.env.project_id).unwrap().unwrap().last_ok_at,
            None
        );
        assert_eq!(l.etag(&retry_key("deep-ion-ai", "demo")).unwrap(), None);
    }

    // GitLab (#350): MRs pelo glab no mesmo ciclo.

    const HOST: &str = "git.exemplo.test";
    const PATH: &str = "deep-ion-ai/demo";
    const TOKEN: &str = "token-de-teste";

    struct Gitlab {
        j: Jira,
        glab: ct_gitlab::fake::FakeGlab,
    }

    /// O cadastro GitLab do projeto e a conexão dele (#277): `host` e
    /// `credential_cmd` são da conexão.
    struct GlCadastro {
        cfg: ct_core::GitlabConfig,
        host: String,
        credential_cmd: String,
    }

    fn gitlab_config() -> GlCadastro {
        GlCadastro {
            cfg: ct_core::GitlabConfig {
                connection: Some(GITLAB_CONN),
                path: PATH.into(),
                clone_url: format!("https://{HOST}/{PATH}.git"),
            },
            host: HOST.into(),
            credential_cmd: format!("printf '{TOKEN}\\n'"),
        }
    }

    fn setup_gitlab(sync: bool, edit: impl FnOnce(&mut GlCadastro)) -> Gitlab {
        let env = TestEnv::new(FakeClaude::exit(0));
        let fake = FakeJira::new(env.tmp.path(), SENHA);
        let glab = ct_gitlab::fake::FakeGlab::new(env.tmp.path(), HOST, TOKEN);
        let mut gl = gitlab_config();
        edit(&mut gl);
        let jira = jira_config(&fake);
        env.assign_provider(jira.tracker(), ForgeConfig::Gitlab(gl.cfg), sync, 1);
        env.cfg.credentials.set_connections(
            vec![
                jira.connection(),
                conexao(
                    GITLAB_CONN,
                    ct_core::provider::ProviderKind::Gitlab,
                    &gl.host,
                    CredentialSource::Command {
                        cmd: gl.credential_cmd,
                    },
                ),
            ],
            Default::default(),
        );
        let cfg = TrackerSyncConfig::new(fake.bin().to_str().unwrap())
            .with_glab_bin(glab.bin().to_str().unwrap());
        let sync = JiraGitlabSync::new(env.sessions.sync_handle(), cfg);
        fake.set_issues(&arvore());
        Gitlab {
            j: Jira { env, fake, sync },
            glab,
        }
    }

    impl Gitlab {
        /// Work item da PROJ-4, em execução, com a branch `PROJ-4`.
        fn work_item(&self) -> i64 {
            let l = self.j.env.sessions.ledger();
            let wi = l
                .ensure_work_item(self.j.env.project_id, 4, WorkItemKind::Issue)
                .unwrap();
            l.set_work_item_branch(wi.id, "PROJ-4", "").unwrap();
            l.set_work_item_status(wi.id, ct_core::WorkItemStatus::EmExecucao, "teste")
                .unwrap();
            wi.id
        }

        fn mr(&self, state: &str) {
            self.glab.set_mrs(
                "PROJ-4",
                &[ct_gitlab::fake::api_mr(
                    HOST, PATH, 7, "PROJ-4", state, "abc123",
                )],
            );
        }

        fn status(&self, wi: i64) -> ct_core::WorkItemStatus {
            self.j
                .env
                .sessions
                .ledger()
                .get_work_item(wi)
                .unwrap()
                .status
        }

        fn completion(&self, wi: i64) -> Option<ct_sessions::completion::Completion> {
            let l = self.j.env.sessions.ledger();
            let p = l.get_project(self.j.env.project_id).unwrap();
            let w = l.get_work_item(wi).unwrap();
            ct_sessions::completion::completion(&l, &p, &w).unwrap()
        }
    }

    /// Critério de aceite da #350: o MR aberto leva a "em revisão" e o
    /// mesclado à conclusão, pelo mesmo caminho do PR (`PrMesclado`).
    #[test]
    fn mr_mesclado_leva_a_conclusao() {
        let g = setup_gitlab(false, |_| {});
        let wi = g.work_item();
        g.mr("opened");
        let r = g.j.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        assert_eq!((r[0].prs, r[0].status_changes), (1, 1));
        assert_eq!(g.status(wi), ct_core::WorkItemStatus::EmRevisao);
        let prs = g.j.env.sessions.ledger().prs_for_work_item(wi).unwrap();
        assert_eq!(prs[0].number, 7, "o iid do MR");
        assert_eq!(
            prs[0].url,
            format!("https://{HOST}/{PATH}/-/merge_requests/7")
        );
        assert_eq!(prs[0].head_sha.as_deref(), Some("abc123"));

        g.mr("merged");
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        // O gatilho do MR mesclado conclui o work item (como o PR), e a
        // conclusão vale para a limpeza.
        assert_eq!(g.status(wi), ct_core::WorkItemStatus::Concluido);
        let c = g.completion(wi).unwrap();
        assert_eq!(
            c.signal,
            ct_sessions::completion::CompletionSignal::WorkItemConcluido
        );
        let events = g.j.env.sessions.ledger().list_events(wi, 50).unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.uid == "gh:pr:deep-ion-ai/demo#7:merged"),
            "{events:?}"
        );
        assert_eq!(
            ct_sessions::completion::CompletionSignal::PrMesclado
                .label_for(ct_core::ForgeKind::Gitlab),
            "MR mesclado"
        );

        // Concluído com o MR mesclado: o ciclo seguinte nem pergunta.
        g.glab.clear_calls();
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        assert!(
            g.glab.calls().iter().all(|c| !c.contains("\tmr\tlist\t")),
            "{:?}",
            g.glab.calls()
        );
    }

    /// O Jira + GitLab não confere o escopo do token (#463): só o
    /// rastreador GitLab precisa do `api`, para criar issues.
    #[test]
    fn jira_gitlab_nao_confere_o_escopo_do_token() {
        let g = setup_gitlab(false, |_| {});
        g.glab.set_scopes(Some(&["read_api"]));
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        assert!(
            g.glab
                .calls()
                .iter()
                .all(|c| !c.contains("personal_access_tokens")),
            "{:?}",
            g.glab.calls()
        );
        assert_eq!(g.j.sync.readiness()[0].gitlab.api_scope, None);
    }

    /// Critério de aceite da #350: o MR fechado sem merge dá o sinal de
    /// fechado (`PrFechado`), sem concluir o work item.
    #[test]
    fn mr_fechado_da_o_sinal_de_fechado() {
        let g = setup_gitlab(false, |_| {});
        let wi = g.work_item();
        g.mr("closed");
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(g.status(wi), ct_core::WorkItemStatus::EmExecucao);
        let c = g.completion(wi).unwrap();
        assert_eq!(
            (c.signal, c.pr),
            (
                ct_sessions::completion::CompletionSignal::PrFechado,
                Some(7)
            )
        );
        assert_eq!(c.signal.label_for(ct_core::ForgeKind::Gitlab), "MR fechado");
    }

    /// Critério de aceite da #134: o MR aberto com job falho e discussão
    /// aberta entra no espelho (checks e review, como o PR do GitHub) e no
    /// `pr_mirror` do hub; o pipeline concluído do mesmo SHA e as
    /// discussões do MR que não mudou não são relidos.
    #[test]
    fn pipeline_e_discussoes_do_mr_entram_no_espelho() {
        use ct_gitlab::fake::{api_discussion, api_job};
        let g = setup_gitlab(true, |_| {});
        let wi = g.work_item();
        g.mr("opened");
        g.glab
            .set_pipelines(7, &[json!({ "id": 300, "sha": "abc123" })]);
        g.glab.set_jobs(
            300,
            &[
                api_job(HOST, PATH, 31, "build", "success"),
                api_job(HOST, PATH, 32, "test", "failed"),
            ],
        );
        g.glab.set_discussions(
            7,
            &[
                api_discussion(
                    "d1",
                    901,
                    5,
                    "fulano",
                    Some(("src/a.rs", 3)),
                    "abc123",
                    false,
                ),
                api_discussion("d2", 902, 6, "beltrano", None, "abc123", false),
                api_discussion("d3", 903, 5, "fulano", None, "abc123", true),
            ],
        );
        g.glab.set_member(5, 40);
        let l = || g.j.env.sessions.ledger();
        l().outbox_ack(i64::MAX).unwrap();
        let r = g.j.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");

        let checks = l().pr_checks_for_work_item(wi).unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].head_sha, "abc123");
        assert_eq!(checks[0].state, ct_ledger::ChecksState::Failure);
        assert_eq!(checks[0].summary().text, "2 checks, 1 falhou");
        let failed: Vec<_> = checks[0].failed().map(|c| c.job_id).collect();
        assert_eq!(failed, [Some(32)]);
        let fb = l().pr_feedback_for_work_item(wi).unwrap();
        assert!(fb[0].read_at_updated.is_some());
        let threads: Vec<_> = fb[0]
            .threads
            .iter()
            .map(|t| (t.id.as_str(), t.external))
            .collect();
        assert_eq!(threads, [("d1", false), ("d2", true)]);
        assert_eq!(fb[0].threads[0].path, "src/a.rs");

        // O hub recebe tudo no `pr_mirror` do MR.
        let out = l().outbox_pending(1000).unwrap();
        let m = out
            .iter()
            .rev()
            .find_map(|e| match &e.change {
                SyncChange::PrMirror(m) => Some(m),
                _ => None,
            })
            .unwrap();
        let f = m.feedback.as_ref().unwrap();
        assert_eq!(f.checks.as_ref().unwrap().checks.len(), 2);
        assert_eq!(f.threads.len(), 2);

        // O log do job falho, sob demanda, pelo glab.
        g.glab.set_trace(32, "passo 1\nerro: teste falhou\n");
        let pid = g.j.env.project_id;
        assert_eq!(
            g.j.sync.job_log_tail(pid, 32, 1024).unwrap().as_deref(),
            Some("passo 1\nerro: teste falhou\n")
        );
        assert_eq!(g.j.sync.job_log_tail(pid, 99, 1024).unwrap(), None);

        // Nada mudou: as discussões não são relidas; o pipeline com job
        // falho é (o job pode ser reexecutado no mesmo commit), mas o MR
        // igual não volta ao outbox.
        // A situação do sync (`tracker_status`) muda a cada ciclo; o MR não.
        let mr_mirrors = || -> Vec<_> {
            l().outbox_pending(1000)
                .unwrap()
                .into_iter()
                .filter(|e| matches!(e.change, SyncChange::PrMirror(_)))
                .collect()
        };
        let pending = mr_mirrors();
        g.glab.clear_calls();
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        let calls = g.glab.calls();
        assert!(calls.iter().any(|c| c.contains("/pipelines")), "{calls:?}");
        assert!(
            calls.iter().all(|c| !c.contains("/discussions")),
            "{calls:?}"
        );
        assert_eq!(mr_mirrors(), pending);

        // O job falho reexecutado passa: o check novo entra no espelho.
        g.glab.set_jobs(
            300,
            &[
                api_job(HOST, PATH, 31, "build", "success"),
                api_job(HOST, PATH, 33, "test", "success"),
            ],
        );
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        let checks = l().pr_checks_for_work_item(wi).unwrap();
        assert!(checks[0]
            .checks
            .iter()
            .all(|c| c.conclusion.as_deref() == Some("success")));
        let out = l().outbox_pending(1000).unwrap();
        let m = out
            .iter()
            .rev()
            .find_map(|e| match &e.change {
                SyncChange::PrMirror(m) => Some(m),
                _ => None,
            })
            .unwrap();
        let mirrored = m.feedback.as_ref().unwrap().checks.as_ref().unwrap();
        assert!(mirrored.checks.iter().any(|c| c.job_id == Some(33)));

        // Tudo verde: o ciclo não pergunta de novo.
        g.glab.clear_calls();
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        let calls = g.glab.calls();
        assert!(
            calls
                .iter()
                .all(|c| !c.contains("/pipelines") && !c.contains("/discussions")),
            "{calls:?}"
        );

        // Push novo (outro SHA) e MR atualizado: relê os dois.
        let mut mr = ct_gitlab::fake::api_mr(HOST, PATH, 7, "PROJ-4", "opened", "def456");
        mr["updated_at"] = json!("2026-10-29T10:00:00Z");
        g.glab.set_mrs("PROJ-4", &[mr]);
        g.glab
            .set_pipelines(7, &[json!({ "id": 301, "sha": "def456" })]);
        g.glab
            .set_jobs(301, &[api_job(HOST, PATH, 41, "test", "running")]);
        g.glab.set_discussions(7, &[]);
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        let checks = l().pr_checks_for_work_item(wi).unwrap();
        assert_eq!(checks[0].head_sha, "def456");
        assert_eq!(checks[0].state, ct_ledger::ChecksState::Pending);
        assert!(l().pr_feedback_for_work_item(wi).unwrap()[0]
            .threads
            .is_empty());
    }

    /// Critério de aceite da #350: o ambiente de sync enfileira o MR como
    /// `pr_mirror`; os outros, não.
    #[test]
    fn ambiente_de_sync_enfileira_pr_mirror() {
        for sync in [true, false] {
            let g = setup_gitlab(sync, |_| {});
            let wi = g.work_item();
            g.mr("opened");
            g.j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
            assert!(g.j.sync.sync_all().unwrap()[0].ok);
            let out = g.j.env.sessions.ledger().outbox_pending(1000).unwrap();
            let mrs: Vec<_> = out
                .iter()
                .filter_map(|e| match &e.change {
                    SyncChange::PrMirror(m) => Some(m),
                    _ => None,
                })
                .collect();
            if !sync {
                assert!(mrs.is_empty(), "{mrs:?}");
                continue;
            }
            assert_eq!(mrs.len(), 1);
            assert_eq!((mrs[0].gh_number, mrs[0].pr.number), (4, 7));
            assert_eq!(mrs[0].pr.head, "PROJ-4");
            let st = out
                .iter()
                .find_map(|e| match &e.change {
                    SyncChange::TrackerStatus(t) => Some(t),
                    _ => None,
                })
                .unwrap();
            assert!(st.readiness.gitlab.api_ok);
            let _ = wi;
        }
    }

    /// Critério de aceite da #350: o token do GitLab chega ao glab só pelo
    /// ambiente do processo, com o host do cadastro, e não aparece em
    /// argv, estado do sync, avisos nem prontidão.
    #[test]
    fn token_do_gitlab_so_no_ambiente_do_glab() {
        let g = setup_gitlab(true, |_| {});
        g.work_item();
        g.mr("opened");
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        let calls = g.glab.calls();
        assert!(
            calls.iter().any(|c| c.contains("\tmr\tlist\t")),
            "{calls:?}"
        );
        for c in &calls {
            assert!(!c.contains(TOKEN), "token no argv: {c}");
            assert!(c.contains(&format!("host={HOST}")), "{c}");
            let expected = if c.starts_with("glab\tversion\t") {
                "token=ausente"
            } else {
                "token=ok"
            };
            assert!(c.contains(expected), "{c}");
        }
        let notices = format!("{:?}", g.j.env.notices());
        let readiness = format!("{:?}", g.j.sync.readiness());
        let outbox = format!(
            "{:?}",
            g.j.env.sessions.ledger().outbox_pending(1000).unwrap()
        );
        for text in [notices, readiness, outbox] {
            assert!(!text.contains(TOKEN));
        }
        let gr = &g.j.sync.readiness()[0].gitlab;
        assert_eq!(gr.cli.as_deref(), Some("1.124.0"));
        assert!(
            gr.credential_ok && gr.api_ok && gr.error.is_none(),
            "{gr:?}"
        );
        assert!(!gr.credential_cached, "o primeiro ciclo roda o comando");
        // No laço, o token vem do cache e a prontidão diz isso; o `sync_now`
        // roda o comando de novo (#268).
        assert!(g.j.sync.sync_all().unwrap()[0].ok);
        assert!(g.j.sync.readiness()[0].gitlab.credential_cached);
        assert!(g.j.sync.sync_now(None).unwrap()[0].ok);
        assert!(!g.j.sync.readiness()[0].gitlab.credential_cached);
    }

    /// GitLab recusando o token, glab ausente ou credencial falhando: o
    /// ciclo falha inteiro (nem as issues do Jira entram), com o motivo e
    /// sem o token.
    #[test]
    fn gitlab_em_erro_derruba_o_ciclo() {
        let g = setup_gitlab(false, |_| {});
        g.glab.fail_401(true);
        let r = g.j.sync.sync_all().unwrap();
        assert_eq!(
            r[0].error.as_deref(),
            Some("o GitLab recusou o token (401)")
        );
        let gr = &g.j.sync.readiness()[0];
        assert!(gr.gitlab.credential_ok && !gr.gitlab.api_ok);
        assert!(gr.jira.credential_ok, "o Jira foi conferido também");
        assert!(g
            .j
            .env
            .sessions
            .ledger()
            .list_issues(g.j.env.project_id)
            .unwrap()
            .is_empty());

        let g = setup_gitlab(false, |c| {
            c.credential_cmd = format!("printf '{TOKEN}\\n'; exit 2")
        });
        let msg = g.j.sync.sync_all().unwrap()[0].error.clone().unwrap();
        assert!(
            msg.starts_with("comando de credencial do GitLab falhou (saída 2)"),
            "{msg}"
        );
        assert!(!msg.contains("token-de-teste\n") && !g.j.sync.readiness()[0].gitlab.credential_ok);

        let g = setup_gitlab(false, |_| {});
        let s = JiraGitlabSync::new(
            g.j.env.sessions.sync_handle(),
            TrackerSyncConfig::new(g.j.fake.bin().to_str().unwrap())
                .with_glab_bin("/nao/existe/glab"),
        );
        let msg = s.sync_all().unwrap()[0].error.clone().unwrap();
        assert_eq!(msg, "glab não encontrado (glab_bin = \"/nao/existe/glab\")");
        assert_eq!(s.readiness()[0].gitlab.cli, None);
    }

    /// Sprint do Jira 8.5.2 (texto do GreenHopper), com o `<null>` escapado.
    fn sprint_gh(id: i64, state: &str, name: &str) -> String {
        format!(
            "com.atlassian.greenhopper.service.sprint.Sprint@1f[id={id},rapidViewId=402,\
             state={state},name={name},startDate=2026-10-26T11:37:15.379-02:00,\
             endDate=2026-11-06T21:37:00.000-02:00,completeDate=&lt;null&gt;,sequence={id},goal=]"
        )
    }

    #[test]
    fn sprints_vao_ao_cache_e_ao_espelho_do_hub() {
        let j = setup(true);
        let mut issues = arvore();
        issues[3]["fields"]["customfield_10600"] = serde_json::json!([
            sprint_gh(2254, "CLOSED", "Sprint 47"),
            sprint_gh(2273, "ACTIVE", "Sprint 48"),
        ]);
        j.fake.set_issues(&issues);
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let l = j.env.sessions.ledger();
        let i = l.get_issue(j.env.project_id, 4).unwrap().unwrap();
        let names: Vec<&str> = i.sprints.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Sprint 47", "Sprint 48"]);
        assert_eq!(i.sprints[1].state, ct_core::SprintState::Active);
        assert!(l
            .get_issue(j.env.project_id, 1)
            .unwrap()
            .unwrap()
            .sprints
            .is_empty());
        let mirrored = l
            .outbox_pending(1000)
            .unwrap()
            .into_iter()
            .find_map(|e| match e.change {
                SyncChange::IssueMirror(m) if m.issue.gh_number == 4 => Some(m.issue),
                _ => None,
            })
            .unwrap();
        assert_eq!(mirrored.sprints, i.sprints);
    }

    /// Depois do sync, os 5 campos padrão estão em `meta`, na ordem e sem
    /// os vazios, no cache e no `issue_mirror` que sobe ao hub.
    #[test]
    fn metadados_vao_ao_cache_e_ao_espelho_do_hub() {
        let j = setup(true);
        let mut issues = arvore();
        issues[3]["fields"]["assignee"] =
            serde_json::json!({ "name": "fulano", "displayName": "Fulano de Tal" });
        j.fake.set_issues(&issues);
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let l = j.env.sessions.ledger();
        let i = l.get_issue(j.env.project_id, 4).unwrap().unwrap();
        let meta: Vec<(&str, &str)> = i
            .meta
            .iter()
            .map(|m| (m.label.as_str(), m.value.as_str()))
            .collect();
        assert_eq!(
            meta,
            [
                ("Situação", "Aberto"),
                ("Tipo", "Tarefa"),
                ("Prioridade", "Média"),
                ("Responsável", "Fulano de Tal"),
                ("Criador", "Autor da Issue"),
            ]
        );
        // Sem responsável: o campo fica de fora.
        let sem = l.get_issue(j.env.project_id, 1).unwrap().unwrap();
        assert!(sem.meta.iter().all(|m| m.field != "assignee"));
        assert_eq!(sem.meta.len(), 4);
        let mirrored = l
            .outbox_pending(1000)
            .unwrap()
            .into_iter()
            .find_map(|e| match e.change {
                SyncChange::IssueMirror(m) if m.issue.gh_number == 4 => Some(m.issue),
                _ => None,
            })
            .unwrap();
        assert_eq!(mirrored.meta, i.meta);
    }

    /// O espelho gravado com a versão 2 (sprints, sem metadados) é relido
    /// uma vez por causa do `MIRROR_VERSION`, e só uma.
    #[test]
    fn espelho_sem_metadados_e_relido_uma_vez() {
        let j = setup(true);
        let mut issues = arvore();
        j.fake.set_issues(&issues);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        // Como ficaria a marca gravada pela versão 2.
        let key = full_mark_key("deep-ion-ai", "demo");
        {
            let l = j.env.sessions.ledger();
            let mark = l.etag(&key).unwrap().unwrap();
            let atual = format!("\"mirror\":{MIRROR_VERSION}");
            assert!(mark.contains(&atual), "{mark}");
            let antiga = mark.replace(&atual, "\"mirror\":2");
            l.apply_github(&GithubSnapshot {
                project_id: j.env.project_id,
                etags: vec![(key.clone(), antiga)],
                synced_at: now_ms(),
                ..GithubSnapshot::default()
            })
            .unwrap();
            l.outbox_ack(i64::MAX).unwrap();
        }
        // O responsável mudou no Jira sem mudar o `updated`.
        issues[1]["fields"]["assignee"] = serde_json::json!({ "name": "fulano" });
        j.fake.set_issues(&issues);
        j.fake.clear_calls();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(j.fake.viewed().len(), 4, "relê tudo uma vez");
        let l = j.env.sessions.ledger();
        let i = l.get_issue(j.env.project_id, 2).unwrap().unwrap();
        assert!(i
            .meta
            .iter()
            .any(|m| m.field == "assignee" && m.value == "fulano"));
        drop(l);
        j.fake.clear_calls();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert!(j.fake.viewed().is_empty(), "{:?}", j.fake.viewed());
    }

    /// O espelho gravado antes das sprints (marca da reconciliação com a
    /// configuração de antes, sem `mirror`) é relido uma vez, e só uma.
    #[test]
    fn espelho_de_versao_anterior_e_relido_uma_vez() {
        let j = setup(true);
        let mut issues = arvore();
        j.fake.set_issues(&issues);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        // Como ficaria a marca gravada pela versão anterior.
        let key = full_mark_key("deep-ion-ai", "demo");
        {
            let l = j.env.sessions.ledger();
            let cfg = l
                .get_project(j.env.project_id)
                .unwrap()
                .tracker
                .jira()
                .cloned()
                .unwrap();
            let antiga = json!({
                "project_key": cfg.project_key,
                "jql": cfg.jql.trim(),
                "type_map": cfg.type_map,
                "epic_link_field": cfg.epic_link_field,
                "epic_name_field": cfg.epic_name_field,
                "url": FAKE_SERVER,
            });
            l.apply_github(&GithubSnapshot {
                project_id: j.env.project_id,
                etags: vec![(key.clone(), format!("{} {antiga}", now_ms()))],
                synced_at: now_ms(),
                ..GithubSnapshot::default()
            })
            .unwrap();
            l.outbox_ack(i64::MAX).unwrap();
        }
        // As issues ganharam sprint no Jira sem mudar o `updated`.
        issues[1]["fields"]["customfield_10600"] =
            serde_json::json!([sprint_gh(2273, "ACTIVE", "Sprint 48")]);
        j.fake.set_issues(&issues);
        j.fake.clear_calls();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(j.fake.viewed().len(), 4, "relê tudo uma vez");
        let l = j.env.sessions.ledger();
        assert_eq!(
            l.get_issue(j.env.project_id, 2).unwrap().unwrap().sprints[0].id,
            2273
        );
        // Só a issue que mudou sobe ao hub.
        let mirrored: Vec<i64> = l
            .outbox_pending(1000)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.change {
                SyncChange::IssueMirror(m) => Some(m.issue.gh_number),
                _ => None,
            })
            .collect();
        assert_eq!(mirrored, [2]);
        assert!(l.etag(&key).unwrap().unwrap().contains("\"mirror\":"));
        drop(l);
        // O ciclo seguinte não relê de novo.
        j.fake.clear_calls();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert!(j.fake.viewed().is_empty(), "{:?}", j.fake.viewed());
    }

    #[test]
    fn recorte_do_ciclo() {
        let cfg = JiraConfig {
            project_key: "P".into(),
            ..JiraConfig::default()
        };
        let fp = fingerprint(&cfg, "");
        let now = 10 * FULL_EVERY_MS;
        let input = |mark: Option<(i64, String)>, last_ok: Option<i64>| TrackerInput {
            cached: HashMap::new(),
            mark,
            last_ok_at: last_ok,
            retry: Vec::new(),
            pinned: Vec::new(),
            work_items: HashSet::new(),
            watched: Vec::new(),
            checks: HashMap::new(),
        };
        // Primeiro ciclo: reconciliação.
        let p = plan(&cfg, "", &input(None, None), now);
        assert_eq!(p.jql, "(statusCategory != 3 OR updated >= -30d)");
        assert!(!p.reread_all && p.mark.is_some());
        // 12 min e 1 s desde o sucesso: 13 + 5.
        let p = plan(
            &cfg,
            "",
            &input(Some((now - 3_600_000, fp.clone())), Some(now - 721_000)),
            now,
        );
        assert_eq!(p.jql, "updated >= -18m");
        assert_eq!(p.mark, None);
        // Reconciliação diária.
        let p = plan(
            &cfg,
            "",
            &input(Some((now - FULL_EVERY_MS, fp.clone())), Some(now - 60_000)),
            now,
        );
        assert!(p.jql.contains("statusCategory") && !p.reread_all);
        // Configuração mudou: relê tudo.
        let p = plan(&cfg, "", &input(Some((now, "x".into())), Some(now)), now);
        assert!(p.jql.contains("statusCategory") && p.reread_all);
        // Só o JQL mudou: reconciliação com poda, sem reler o que não mudou.
        let novo = JiraConfig {
            jql: "labels = web".into(),
            ..cfg.clone()
        };
        let p = plan(&novo, "", &input(Some((now, fp.clone())), Some(now)), now);
        assert_eq!(
            p.jql,
            "(labels = web) AND (statusCategory != 3 OR updated >= -30d)"
        );
        assert!(!p.reread_all && p.prune && p.filter_changed);
        // Reconciliação diária com o mesmo JQL: poda, com a proteção.
        let fp_novo = fingerprint(&novo, "");
        let p = plan(
            &novo,
            "",
            &input(Some((now - FULL_EVERY_MS, fp_novo)), Some(now - 60_000)),
            now,
        );
        assert!(p.prune && !p.filter_changed && !p.reread_all);
        // Cadastro anterior sem JQL: poda pelo limite; o incremental nunca
        // poda.
        let p = plan(&cfg, "", &input(None, None), now);
        assert!(p.prune);
        let p = plan(
            &cfg,
            "",
            &input(Some((now - 3_600_000, fp.clone())), Some(now - 721_000)),
            now,
        );
        assert!(!p.prune && !p.filter_changed);
        // Marca de antes do modo e do limite (só com o `jql`): o filtro
        // mudou (a primeira poda pelo limite passa pela proteção), sem reler.
        let mut antiga: serde_json::Value = serde_json::from_str(&fingerprint(&novo, "")).unwrap();
        antiga.as_object_mut().unwrap().remove("active_sprint_only");
        antiga.as_object_mut().unwrap().remove("max_issues");
        let p = plan(
            &novo,
            "",
            &input(Some((now - 60_000, antiga.to_string())), Some(now - 60_000)),
            now,
        );
        assert!(p.prune && p.filter_changed && !p.reread_all, "{p:?}");
        assert!(p.mark.is_some(), "reconciliação");
        // Modo sprint ativa: o JQL do cadastro é ignorado; mudar o modo ou o
        // limite é mudança de filtro.
        let sprint = JiraConfig {
            active_sprint_only: true,
            ..novo.clone()
        };
        let p = plan(&sprint, "", &input(None, None), now);
        assert_eq!(
            p.jql,
            "(sprint in openSprints()) AND (statusCategory != 3 OR updated >= -30d)"
        );
        assert!(p.prune);
        let p = plan(
            &sprint,
            "",
            &input(Some((now, fingerprint(&novo, ""))), Some(now)),
            now,
        );
        assert!(p.filter_changed && !p.reread_all);
        let limite = JiraConfig {
            max_issues: 50,
            ..novo.clone()
        };
        let p = plan(
            &limite,
            "",
            &input(Some((now, fingerprint(&novo, ""))), Some(now)),
            now,
        );
        assert!(p.filter_changed && !p.reread_all && p.mark.is_some());
    }

    /// Mudar os campos do projeto (incluir, trocar o rótulo, reordenar ou
    /// remover) relê todas as issues; o projeto sem eles mantém a marca.
    #[test]
    fn campos_do_projeto_releem_tudo() {
        let extra = |id: &str, label: &str| ct_core::JiraExtraField {
            id: id.into(),
            label: label.into(),
        };
        let cfg = JiraConfig {
            project_key: "P".into(),
            ..JiraConfig::default()
        };
        assert!(read_fingerprint(&cfg, "").get("extra_fields").is_none());
        let now = 10 * FULL_EVERY_MS;
        let input = |fp: String| TrackerInput {
            cached: HashMap::new(),
            mark: Some((now - 60_000, fp)),
            last_ok_at: Some(now - 60_000),
            retry: Vec::new(),
            pinned: Vec::new(),
            work_items: HashSet::new(),
            watched: Vec::new(),
            checks: HashMap::new(),
        };
        let com = |fields: Vec<ct_core::JiraExtraField>| JiraConfig {
            extra_fields: fields,
            ..cfg.clone()
        };
        let um = com(vec![extra("customfield_1", "A")]);
        let p = plan(&um, "", &input(fingerprint(&cfg, "")), now);
        assert!(
            p.reread_all && p.mark.is_some() && !p.filter_changed,
            "{p:?}"
        );
        // Mesma lista (espaços à parte): incremental, sem reler.
        let igual = com(vec![extra(" customfield_1 ", "A ")]);
        let p = plan(&igual, "", &input(fingerprint(&um, "")), now);
        assert!(!p.reread_all && p.mark.is_none(), "{p:?}");
        for outro in [
            com(vec![extra("customfield_1", "B")]),
            com(vec![
                extra("customfield_1", "A"),
                extra("customfield_2", "C"),
            ]),
            com(vec![
                extra("customfield_2", "C"),
                extra("customfield_1", "A"),
            ]),
            cfg.clone(),
        ] {
            let p = plan(&outro, "", &input(fingerprint(&um, "")), now);
            assert!(p.reread_all, "{:?}", outro.extra_fields);
        }
    }

    #[test]
    fn limite_fica_com_as_mais_recentes_e_poda_o_resto() {
        let j = setup(true);
        j.fake.set_issues(&tarefas(6));
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4, 5, 6]);
        {
            let l = j.env.sessions.ledger();
            l.ensure_work_item(j.env.project_id, 1, WorkItemKind::Issue)
                .unwrap();
            l.outbox_ack(i64::MAX).unwrap();
        }
        // O limite cai para 3: ficam as 3 mais recentes (6, 5, 4; o falso
        // devolve sem o `--reverse` a ordem inversa) e a 1, com work item.
        let mut cfg = jira_config(&j.fake);
        cfg.max_issues = 3;
        assign(&j.env, cfg, true, 2);
        j.fake.clear_calls();
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        assert_eq!(numbers(&j.env), vec![1, 4, 5, 6]);
        let mut removed = removed_in_outbox(&j.env);
        removed.sort();
        assert_eq!(removed, vec![2, 3]);
        assert!(j.fake.viewed().is_empty(), "nada mudou: nada é relido");
        let lists: Vec<String> = j
            .fake
            .calls()
            .into_iter()
            .filter(|c| c.contains("\tissue\tlist\t"))
            .collect();
        assert!(!lists.is_empty());
        assert!(lists
            .iter()
            .all(|c| !c.contains("--reverse") && c.contains("--paginate\t0:3\t")));
    }

    /// Ambiente de sync com JQL `labels = web` e as issues 1 a 6 já
    /// espelhadas (o cadastro antes era sem JQL); `inside` = as que o JQL
    /// traz agora.
    fn com_jql(inside: &[i64]) -> Jira {
        let j = setup(true);
        let mut issues = tarefas(6);
        // 5 é sub-tarefa de 6 (pai fora do JQL junto com a filha).
        issues[4]["fields"]["parent"] = serde_json::json!({ "key": "PROJ-6" });
        issues[4]["fields"]["issuetype"]["subtask"] = true.into();
        j.fake.set_issues(&issues);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4, 5, 6]);
        let mut cfg = jira_config(&j.fake);
        cfg.jql = "labels = web".into();
        assign(&j.env, cfg, true, 2);
        let dentro: Vec<Value> = issues
            .iter()
            .filter(|v| inside.contains(&v["key"].as_str().unwrap()[5..].parse::<i64>().unwrap()))
            .cloned()
            .collect();
        j.fake.set_issues(&dentro);
        j.fake.set_list_for("labels = web", Some(&dentro));
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        j.fake.clear_calls();
        j
    }

    fn removed_in_outbox(env: &TestEnv) -> Vec<i64> {
        env.sessions
            .ledger()
            .outbox_pending(1000)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.change {
                SyncChange::IssueMirror(m) if m.removed => Some(m.issue.gh_number),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn mudar_o_jql_poda_o_espelho_sem_reler_tudo() {
        let j = com_jql(&[1, 2]);
        let r = j.sync.sync_all().unwrap();
        assert!(r[0].ok, "{r:?}");
        assert!(j.fake.viewed().is_empty(), "nada mudou: nada é relido");
        assert_eq!(numbers(&j.env), vec![1, 2]);
        let mut removed = removed_in_outbox(&j.env);
        removed.sort();
        assert_eq!(removed, vec![3, 4, 5, 6], "o hub recebe a remoção");
        // A listagem do JQL puro foi feita, além do recorte.
        assert!(j.fake.list_filters().iter().any(|f| f == "labels = web"));
    }

    #[test]
    fn issue_com_work_item_e_o_pai_dela_ficam_e_sao_lidos_pela_chave() {
        let j = com_jql(&[1, 2]);
        {
            let l = j.env.sessions.ledger();
            // Concluído conta: qualquer status.
            let wi = l
                .ensure_work_item(j.env.project_id, 5, WorkItemKind::Issue)
                .unwrap();
            l.set_work_item_status(wi.id, WorkItemStatus::Concluido, "teste")
                .unwrap();
            l.outbox_ack(i64::MAX).unwrap();
        }
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(
            numbers(&j.env),
            vec![1, 2, 5, 6],
            "5 tem work item, 6 é o pai"
        );
        let mut removed = removed_in_outbox(&j.env);
        removed.sort();
        assert_eq!(removed, vec![3, 4]);
        let l = j.env.sessions.ledger();
        assert_eq!(
            l.etag(&pinned_key("deep-ion-ai", "demo"))
                .unwrap()
                .as_deref(),
            Some("PROJ-5 PROJ-6")
        );
        drop(l);
        // No ciclo seguinte (incremental), as mantidas são lidas pela chave
        // e atualizadas, mesmo fora do JQL.
        let mut cinco = api_issue("PROJ-5", "Tarefa", "done");
        cinco["fields"]["parent"] = serde_json::json!({ "key": "PROJ-6" });
        cinco["fields"]["issuetype"]["subtask"] = true.into();
        j.fake.set_view(&cinco);
        j.fake.set_view(&api_issue("PROJ-6", "Tarefa", "new"));
        j.fake.clear_calls();
        assert!(j.sync.sync_all().unwrap()[0].ok);
        let mut viewed = j.fake.viewed();
        viewed.sort();
        assert_eq!(viewed, vec!["PROJ-5", "PROJ-6"]);
        let l = j.env.sessions.ledger();
        assert_eq!(
            l.get_issue(j.env.project_id, 5).unwrap().unwrap().state,
            "closed"
        );
    }

    #[test]
    fn listagem_do_jql_falhando_ou_vazia_nao_poda() {
        let j = com_jql(&[1, 2]);
        j.fake.set_list_for("labels = web", None);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4, 5, 6]);
        assert!(removed_in_outbox(&j.env).is_empty());

        let j = com_jql(&[1, 2]);
        j.fake.set_list_for("labels = web", Some(&[]));
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn poda_grande_com_o_mesmo_jql_e_recusada() {
        // O JQL acabou de mudar: a poda de 4 em 6 acontece.
        let j = com_jql(&[1, 2, 3, 4, 5, 6]);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env).len(), 6);
        // Na reconciliação seguinte, com o mesmo JQL, a listagem vem só com
        // a 1: tirar 5 de 6 é tido como erro.
        let um: Vec<Value> = tarefas(1);
        j.fake.set_list_for("labels = web", Some(&um));
        let key = full_mark_key("deep-ion-ai", "demo");
        {
            // Marca de mais de um dia: o próximo ciclo é reconciliação.
            let l = j.env.sessions.ledger();
            let mark = l.etag(&key).unwrap().unwrap();
            let (_, fp) = mark.split_once(' ').unwrap();
            l.apply_github(&GithubSnapshot {
                project_id: j.env.project_id,
                etags: vec![(key.clone(), format!("{} {fp}", now_ms() - FULL_EVERY_MS))],
                synced_at: now_ms(),
                ..GithubSnapshot::default()
            })
            .unwrap();
        }
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env).len(), 6, "sem poda");
        // Com o JQL mudado, a mesma poda grande acontece.
        let mut cfg = jira_config(&j.fake);
        cfg.jql = "labels = outra".into();
        assign(&j.env, cfg, true, 3);
        j.fake.set_list_for("labels = outra", Some(&um));
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env), vec![1]);
    }

    /// Marca da reconciliação com mais de um dia: o próximo ciclo é
    /// reconciliação (com poda, no projeto com JQL).
    fn envelhece_a_marca(j: &Jira) {
        let key = full_mark_key("deep-ion-ai", "demo");
        let l = j.env.sessions.ledger();
        let mark = l.etag(&key).unwrap().unwrap();
        let (_, fp) = mark.split_once(' ').unwrap();
        l.apply_github(&GithubSnapshot {
            project_id: j.env.project_id,
            etags: vec![(key.clone(), format!("{} {fp}", now_ms() - FULL_EVERY_MS))],
            synced_at: now_ms(),
            ..GithubSnapshot::default()
        })
        .unwrap();
    }

    fn mirrored_in_outbox(env: &TestEnv) -> Vec<i64> {
        let mut v: Vec<i64> = env
            .sessions
            .ledger()
            .outbox_pending(1000)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.change {
                SyncChange::IssueMirror(m) if !m.removed => Some(m.issue.gh_number),
                _ => None,
            })
            .collect();
        v.sort();
        v
    }

    /// Projeto com JQL (1 a 4 dentro) já podado, e a 7 (fora do JQL, Epic
    /// Link para o épico 8, também fora) só no `issue view`.
    fn fora_do_jql() -> Jira {
        let j = com_jql(&[1, 2, 3, 4]);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4]);
        let mut sete = api_issue("PROJ-7", "Tarefa", "new");
        sete["fields"]["customfield_10601"] = "PROJ-8".into();
        j.fake.set_view(&sete);
        j.fake.set_view(&api_issue("PROJ-8", "Épico", "new"));
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        j.fake.clear_calls();
        j
    }

    #[test]
    fn normaliza_a_chave_pelo_projeto() {
        let env = TestEnv::new(FakeClaude::exit(0));
        let fake = FakeJira::new(env.tmp.path(), SENHA);
        let cfg = JiraConfig {
            project_key: "ACME".into(),
            ..jira_config(&fake).cfg
        };
        let ok = |s: &str| normalize_issue_key(&cfg, s).unwrap();
        assert_eq!(ok("ACME-123"), ("ACME-123".into(), 123));
        assert_eq!(ok("  acme-123 "), ("ACME-123".into(), 123));
        assert_eq!(ok("123"), ("ACME-123".into(), 123));
        assert_eq!(
            ok("https://jira.example.com/browse/ACME-123"),
            ("ACME-123".into(), 123)
        );
        assert_eq!(
            ok("https://jira.example.com/browse/ACME-123?focus=1"),
            ("ACME-123".into(), 123)
        );
        assert_eq!(
            normalize_issue_key(&cfg, "OUTRO-5").unwrap_err(),
            "OUTRO-5 é de outro projeto: este projeto usa a chave ACME"
        );
        for bad in ["", "ACME", "ACME-", "ACME-x1", "0", "ACME-0", "-5"] {
            assert_eq!(
                normalize_issue_key(&cfg, bad).unwrap_err(),
                format!("chave inválida: \"{bad}\" (use ACME-123 ou só o número)"),
                "{bad}"
            );
        }
    }

    /// #148: a issue de fora do JQL e o épico pai entram no cache do
    /// ambiente e no outbox (`issue_mirror`, para o hub); de novo, já no
    /// espelho, sem chamar o Jira.
    #[test]
    fn issue_pelo_id_entra_com_o_epico_e_sobe_ao_hub() {
        let j = fora_do_jql();
        let r = j.sync.add_issue(j.env.project_id, "proj-7").unwrap();
        assert_eq!(
            r,
            TrackerIssueAdded {
                key: "PROJ-7".into(),
                number: 7,
                title: "Resumo de PROJ-7".into(),
                already: false,
                ancestors: vec![8],
                work_item: false,
                warning: None,
            }
        );
        assert_eq!(j.fake.viewed(), vec!["PROJ-7", "PROJ-8"]);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4, 7, 8]);
        let tree = j
            .env
            .sessions
            .ledger()
            .project_tree(j.env.project_id)
            .unwrap();
        let epico = tree.roots.iter().find(|n| n.issue.gh_number == 8).unwrap();
        assert_eq!(epico.children[0].issue.gh_number, 7);
        assert_eq!(mirrored_in_outbox(&j.env), vec![7, 8], "sobem ao hub");

        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        j.fake.clear_calls();
        let r = j.sync.add_issue(j.env.project_id, "7").unwrap();
        assert!(r.already && r.ancestors.is_empty(), "{r:?}");
        assert!(j.fake.calls().is_empty(), "do espelho, sem chamar o Jira");
        assert!(mirrored_in_outbox(&j.env).is_empty());
    }

    /// Sub-task: a história e o épico dela vêm juntos; o pai que já está no
    /// espelho não é lido de novo.
    #[test]
    fn sub_task_traz_a_historia_e_o_epico() {
        let j = fora_do_jql();
        let mut historia = api_issue("PROJ-9", "História", "new");
        historia["fields"]["customfield_10601"] = "PROJ-8".into();
        j.fake.set_view(&historia);
        let mut sub = api_issue("PROJ-10", "Sub-tarefa", "new");
        sub["fields"]["issuetype"]["subtask"] = true.into();
        sub["fields"]["parent"] = serde_json::json!({ "key": "PROJ-9" });
        j.fake.set_view(&sub);
        let r = j.sync.add_issue(j.env.project_id, "PROJ-10").unwrap();
        assert_eq!(r.ancestors, vec![9, 8]);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4, 8, 9, 10]);

        // A 7 tem o épico 8, já no espelho: só ela é lida.
        j.fake.clear_calls();
        let r = j.sync.add_issue(j.env.project_id, "7").unwrap();
        assert!(r.ancestors.is_empty(), "{r:?}");
        assert_eq!(j.fake.viewed(), vec!["PROJ-7"]);
    }

    /// O pai que falha na leitura não impede a issue: vai no aviso.
    #[test]
    fn pai_que_falha_vira_aviso() {
        let j = fora_do_jql();
        j.fake.remove_view("PROJ-8");
        let r = j.sync.add_issue(j.env.project_id, "7").unwrap();
        assert!(r.ancestors.is_empty());
        assert_eq!(
            r.warning.as_deref(),
            Some("o pai PROJ-8 não foi lido: PROJ-8 não existe no Jira (ou a credencial não tem acesso a ela)")
        );
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4, 7]);
    }

    /// Sem work item, a issue adicionada (e o épico dela) sai na
    /// reconciliação seguinte; com work item, as duas ficam.
    #[test]
    fn adicionada_sem_work_item_sai_na_reconciliacao_e_com_work_item_fica() {
        let j = fora_do_jql();
        assert!(!j.sync.add_issue(j.env.project_id, "7").unwrap().work_item);
        j.env.sessions.ledger().outbox_ack(i64::MAX).unwrap();
        envelhece_a_marca(&j);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4]);
        let mut removed = removed_in_outbox(&j.env);
        removed.sort();
        assert_eq!(removed, vec![7, 8], "o hub recebe a remoção");

        let j = fora_do_jql();
        j.sync.add_issue(j.env.project_id, "7").unwrap();
        j.env
            .sessions
            .ledger()
            .ensure_work_item(j.env.project_id, 7, WorkItemKind::Issue)
            .unwrap();
        // Com o work item, a resposta diz que ela fica.
        assert!(j.sync.add_issue(j.env.project_id, "7").unwrap().work_item);
        envelhece_a_marca(&j);
        assert!(j.sync.sync_all().unwrap()[0].ok);
        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4, 7, 8]);
    }

    /// Cada erro com a sua mensagem, sem nada gravado.
    #[test]
    fn erros_da_adicao_pelo_id() {
        let j = fora_do_jql();
        let pid = j.env.project_id;
        let err = |k: &str| j.sync.add_issue(pid, k).unwrap_err().to_string();

        // Não existe (404 do jira-cli).
        assert_eq!(
            err("PROJ-99"),
            "PROJ-99 não existe no Jira (ou a credencial não tem acesso a ela)"
        );
        // Outro projeto: digitada, sem chamar o Jira, ou movida no Jira.
        j.fake.clear_calls();
        assert_eq!(
            err("OUTRO-7"),
            "OUTRO-7 é de outro projeto: este projeto usa a chave PROJ"
        );
        assert!(j.fake.calls().is_empty());
        let mut movida = api_issue("OUTRO-3", "Tarefa", "new");
        movida["key"] = "OUTRO-3".into();
        std::fs::write(
            j.fake
                .config_file()
                .parent()
                .unwrap()
                .join("issues/PROJ-11.json"),
            movida.to_string(),
        )
        .unwrap();
        assert_eq!(
            err("11"),
            "PROJ-11 é de outro projeto: o Jira a devolveu como OUTRO-3, e este projeto usa a chave PROJ"
        );
        // Tipo ignorado pelo `type_map`.
        let mut cfg = jira_config(&j.fake);
        cfg.jql = "labels = web".into();
        cfg.type_map
            .insert("Teste".into(), ct_core::JiraTypeRole::Ignore);
        assign(&j.env, cfg, true, 3);
        j.fake.set_view(&api_issue("PROJ-12", "Teste", "new"));
        assert_eq!(
            err("PROJ-12"),
            "PROJ-12 é do tipo \"Teste\", que o mapa de tipos do projeto ignora"
        );
        // Senha recusada e comando de credencial falhando.
        j.fake.fail_view_401("PROJ-7", true);
        assert_eq!(err("7"), "Jira, PROJ-7: o Jira recusou a credencial (401)");
        j.fake.fail_view_401("PROJ-7", false);
        let mut cfg = jira_config(&j.fake);
        cfg.credential_cmd = "exit 3".into();
        assign(&j.env, cfg, true, 4);
        let e = err("7");
        assert!(
            e.starts_with("Jira, PROJ-7: comando de credencial do Jira falhou"),
            "{e}"
        );
        assert!(!e.contains(SENHA));

        assert_eq!(numbers(&j.env), vec![1, 2, 3, 4], "nada gravado");
        assert!(mirrored_in_outbox(&j.env).is_empty());
    }
}
