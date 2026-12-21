//! Issues do GitLab → espelho (épico #460): a listagem por `updated_after`,
//! a leitura de uma issue com a hierarquia de work items e o JSON da API →
//! linha do espelho (`issue_cache`).
//!
//! O GitLab Free não tem Epics: o épico é a issue com a `epic_label` do
//! cadastro, e as sub-issues são os itens filhos dela na hierarquia de work
//! items (só o GraphQL os expõe; a REST das issues não traz o pai).

use crate::cli::{encode, parse_json, GitlabError, Glab, PAGE_SIZE};
use ct_core::GitlabLabelRole;
use ct_core::GitlabTrackerConfig;
use ct_ledger::{IssueMeta, IssueRow};
use ct_proc::Secret;
use serde_json::Value;
use std::time::{Duration, Instant};

/// Prazo da listagem inteira (todas as páginas); cada chamada ainda tem o
/// [`crate::DEADLINE`] do glab.
pub const LIST_DEADLINE: Duration = Duration::from_secs(120);
/// Teto de páginas de uma listagem (`PAGE_SIZE` × 200 = 20 mil issues).
const MAX_PAGES: usize = 200;
/// Filhos por página da hierarquia (o máximo do GraphQL do GitLab).
const CHILDREN_PAGE: usize = 100;
/// Teto de páginas de filhos de um item.
const MAX_CHILD_PAGES: usize = 50;

/// Filtro da listagem de issues do projeto.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueQuery {
    /// Só as issues atualizadas a partir deste instante (ms Unix); `None` =
    /// todas.
    pub updated_after: Option<i64>,
    /// Só as issues com todas estas labels.
    pub labels: Vec<String>,
    /// Só as issues deste milestone (título); vazio = qualquer um.
    pub milestone: String,
    /// Só as `n` mais recentes por `updated_at` (ordem decrescente); `None`
    /// = todas, em ordem crescente, que não pula issue atualizada durante a
    /// paginação.
    pub limit: Option<usize>,
}

impl IssueQuery {
    /// O filtro do cadastro (labels e milestone) com `updated_after` e o
    /// `limit` do sync.
    pub fn from_config(
        cfg: &GitlabTrackerConfig,
        updated_after: Option<i64>,
        limit: Option<usize>,
    ) -> Self {
        IssueQuery {
            updated_after,
            labels: cfg.labels.clone(),
            milestone: cfg.milestone.trim().to_string(),
            limit,
        }
    }

    /// `state=all&order_by=updated_at&sort=…&per_page=…&page=<n>` e os
    /// filtros. Tudo vai na query do endpoint, não em `-F`: fica a mesma
    /// com qualquer versão do glab.
    fn query_string(&self, page: usize) -> String {
        let sort = if self.limit.is_some() { "desc" } else { "asc" };
        let mut q = format!(
            "scope=all&state=all&order_by=updated_at&sort={sort}&per_page={PAGE_SIZE}&page={page}"
        );
        if let Some(ms) = self.updated_after {
            q.push_str(&format!("&updated_after={}", encode(&iso_utc(ms))));
        }
        let labels: Vec<&str> = self
            .labels
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        if !labels.is_empty() {
            // O GitLab separa as labels por vírgula: a vírgula de dentro
            // do nome não existe (ele a recusa).
            q.push_str(&format!("&labels={}", encode(&labels.join(","))));
        }
        if !self.milestone.trim().is_empty() {
            q.push_str(&format!("&milestone={}", encode(self.milestone.trim())));
        }
        q
    }
}

/// Pai e filhos de uma issue na hierarquia de work items (números `iid` do
/// projeto).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hierarchy {
    pub parent: Option<i64>,
    pub children: Vec<i64>,
}

impl Glab {
    /// Issues do projeto (abertas e fechadas), de 100 em 100 até vir uma
    /// página menor (ou até o `limit`): `projects/<path>/issues?…`. A
    /// listagem inteira tem o prazo [`LIST_DEADLINE`]. Cada item é o objeto
    /// da API v4.
    pub fn list_issues(
        &self,
        token: &Secret,
        path: &str,
        q: &IssueQuery,
    ) -> Result<Vec<Value>, GitlabError> {
        self.list_issues_within(token, path, q, LIST_DEADLINE)
    }

    /// [`Glab::list_issues`] com o prazo da listagem inteira.
    pub fn list_issues_within(
        &self,
        token: &Secret,
        path: &str,
        q: &IssueQuery,
        total: Duration,
    ) -> Result<Vec<Value>, GitlabError> {
        let started = Instant::now();
        let limit = q.limit.unwrap_or(usize::MAX);
        let mut all: Vec<Value> = Vec::new();
        for page in 1..=MAX_PAGES {
            if started.elapsed() >= total {
                return Err(GitlabError::Timeout(total.as_secs().max(1)));
            }
            let endpoint = format!("projects/{}/issues?{}", encode(path), q.query_string(page));
            let items = match parse_json(&self.api(token, &endpoint, &[])?)? {
                Value::Array(a) => a,
                Value::Null => Vec::new(),
                _ => return Err(GitlabError::Parse("issues não é uma lista".into())),
            };
            let n = items.len();
            all.extend(items);
            if n < PAGE_SIZE || all.len() >= limit {
                break;
            }
        }
        all.truncate(limit);
        Ok(all)
    }

    /// Uma issue (`projects/<path>/issues/<iid>`): labels, estado,
    /// milestone, responsáveis e descrição. Falta = [`GitlabError::Missing`].
    pub fn issue(&self, token: &Secret, path: &str, iid: i64) -> Result<Value, GitlabError> {
        let endpoint = format!("projects/{}/issues/{iid}", encode(path));
        let v = parse_json(&self.api(token, &endpoint, &[])?)?;
        if v.is_object() {
            Ok(v)
        } else {
            Err(GitlabError::Parse(format!("issue {iid} não é um objeto")))
        }
    }

    /// Pai e filhos da issue `iid` na hierarquia de work items (GraphQL).
    /// Issue sem o item de work item (instância antiga) = sem pai nem
    /// filhos. Os filhos de outro projeto ficam de fora: o `iid` deles
    /// colidiria com o das issues deste.
    pub fn hierarchy(
        &self,
        token: &Secret,
        path: &str,
        iid: i64,
    ) -> Result<Hierarchy, GitlabError> {
        let mut h = Hierarchy::default();
        let mut after: Option<String> = None;
        for _ in 0..MAX_CHILD_PAGES {
            let query = hierarchy_query(path, iid, after.as_deref());
            let out = self.api(token, "graphql", &["-f", format!("query={query}").as_str()])?;
            let v = parse_json(&out)?;
            if let Some(e) = graphql_error(&v) {
                return Err(GitlabError::Failed(e));
            }
            let Some(w) = hierarchy_widget(&v) else {
                return Ok(h);
            };
            if after.is_none() {
                h.parent = w
                    .pointer("/parent/iid")
                    .and_then(iid_of)
                    .filter(|p| in_project(w.get("parent"), path) && *p != iid);
            }
            let nodes = w.pointer("/children/nodes").and_then(Value::as_array);
            for n in nodes.into_iter().flatten() {
                if let Some(c) = iid_of(n.get("iid").unwrap_or(&Value::Null)) {
                    if c != iid && in_project(Some(n), path) && !h.children.contains(&c) {
                        h.children.push(c);
                    }
                }
            }
            let next = w
                .pointer("/children/pageInfo")
                .filter(|p| p.get("hasNextPage").and_then(Value::as_bool) == Some(true))
                .and_then(|p| p.get("endCursor"))
                .and_then(Value::as_str)
                .map(String::from);
            match next {
                Some(c) => after = Some(c),
                None => break,
            }
        }
        Ok(h)
    }
}

/// A consulta GraphQL do item da issue (o `iid` é o do projeto).
fn hierarchy_query(path: &str, iid: i64, after: Option<&str>) -> String {
    let lit = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
    let after = after
        .map(|c| format!(", after: {}", lit(c)))
        .unwrap_or_default();
    format!(
        "query {{ project(fullPath: {}) {{ workItems(iid: {}) {{ nodes {{ widgets {{ type \
         ... on WorkItemWidgetHierarchy {{ parent {{ iid webUrl }} \
         children(first: {CHILDREN_PAGE}{after}) {{ nodes {{ iid webUrl }} \
         pageInfo {{ hasNextPage endCursor }} }} }} }} }} }} }} }}",
        lit(path),
        lit(&iid.to_string()),
    )
}

/// `errors` da resposta GraphQL, sem dados: vira a mensagem do erro.
fn graphql_error(v: &Value) -> Option<String> {
    let errs = v.get("errors").and_then(Value::as_array)?;
    if errs.is_empty()
        || v.pointer("/data/project/workItems")
            .is_some_and(|d| !d.is_null())
    {
        return None;
    }
    let msg = errs
        .iter()
        .filter_map(|e| e.get("message").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("; ");
    Some(format!("GraphQL: {msg}"))
}

/// O widget de hierarquia do primeiro item da resposta.
fn hierarchy_widget(v: &Value) -> Option<&Value> {
    v.pointer("/data/project/workItems/nodes/0/widgets")?
        .as_array()?
        .iter()
        .find(|w| w.get("children").is_some() || w.get("parent").is_some())
}

/// `iid` do GraphQL (string) ou da REST (número).
fn iid_of(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| *n > 0)
}

/// O item é do projeto `path`? Pela `webUrl` (`…/<path>/-/work_items/n`);
/// sem ela, vale.
fn in_project(item: Option<&Value>, path: &str) -> bool {
    let Some(url) = item
        .and_then(|i| i.get("webUrl"))
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
    else {
        return true;
    };
    url.to_lowercase()
        .contains(&format!("/{}/-/", path.trim_matches('/').to_lowercase()))
}

/// ms Unix → `2026-10-28T13:15:30Z` (UTC), o formato do `updated_after`.
fn iso_utc(ms: i64) -> String {
    const DAY_MS: i64 = 86_400_000;
    let (y, m, d) = ct_core::civil_from_days(ms.div_euclid(DAY_MS));
    let s = ms.rem_euclid(DAY_MS) / 1000;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

/// `opened` → `open`, `closed` → `closed`; `None` = estado desconhecido.
pub fn issue_state(state: &str) -> Option<&'static str> {
    match state {
        "opened" => Some("open"),
        "closed" => Some("closed"),
        _ => None,
    }
}

/// Descrição da issue em Markdown, para o "Ver issue": a do GitLab já é
/// Markdown, só sem o `\r\n`. Sem descrição, vazio.
pub fn description_markdown(v: &Value) -> String {
    v.get("description")
        .and_then(Value::as_str)
        .map(|s| s.replace("\r\n", "\n").trim().to_string())
        .unwrap_or_default()
}

/// Labels da issue: a API traz strings (ou objetos, com
/// `with_labels_details`), sem vazios nem repetidas (sem caixa).
fn labels_of(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in v
        .get("labels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = l
            .as_str()
            .or_else(|| l.get("name").and_then(Value::as_str))
            .map(str::trim)
            .unwrap_or("");
        if !name.is_empty() && !out.iter().any(|o| ct_core::same_label(o, name)) {
            out.push(name.to_string());
        }
    }
    out
}

/// `username` de cada responsável (`assignees`, com `assignee` de
/// alternativa), sem vazios nem repetidos: é o que se compara com o "eu"
/// do rastreador (#149).
pub fn assignee_ids(v: &Value) -> Vec<String> {
    let list = v.get("assignees").and_then(Value::as_array);
    let single = v.get("assignee").filter(|a| a.is_object());
    let mut out: Vec<String> = Vec::new();
    for a in list.into_iter().flatten().chain(single) {
        let Some(u) = a.get("username").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if !u.is_empty() && !out.iter().any(|o| ct_core::same_identity(o, u)) {
            out.push(u.to_string());
        }
    }
    out
}

/// Nome de exibição dos responsáveis, para o `meta`.
fn assignee_names(v: &Value) -> String {
    let list = v.get("assignees").and_then(Value::as_array);
    let single = v.get("assignee").filter(|a| a.is_object());
    list.into_iter()
        .flatten()
        .chain(single)
        .filter_map(|a| {
            ["name", "username"]
                .iter()
                .find_map(|k| a.get(*k).and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .fold(Vec::<&str>::new(), |mut acc, n| {
            if !acc.contains(&n) {
                acc.push(n);
            }
            acc
        })
        .join(", ")
}

/// Issue da API v4 + pai e filhos (a hierarquia, [`Glab::hierarchy`]) →
/// linha do espelho. `None` para a issue de papel `ignore`, o estado
/// desconhecido e o objeto incompleto.
///
/// - o papel vem das labels do cadastro (`label_map`): `bug` e `chore`
///   viram as labels `bug` e `chore`, como no GitHub (prefixo da branch), e
///   `ignore` tira a issue do espelho (vale a primeira label com papel; se
///   há `ignore` entre as de papel, ele ganha);
/// - a issue com a `epic_label` é épico e tem sub-issues mesmo sem filhos
///   lidos (o sync de épicos olha os filhos dela);
/// - `parent_number` é o pai da hierarquia, nunca a própria issue;
/// - `number` = `iid`, `url` = `web_url`, `state`: `opened` → `open`;
/// - os metadados são a situação, o milestone e os responsáveis;
/// - o hash do corpo é o da descrição em Markdown
///   ([`description_markdown`]).
pub fn issue_row(v: &Value, hierarchy: &Hierarchy, cfg: &GitlabTrackerConfig) -> Option<IssueRow> {
    let number = v.get("iid")?.as_i64().filter(|n| *n > 0)?;
    let state = issue_state(v.get("state")?.as_str()?)?;
    let title = v.get("title")?.as_str()?.to_string();
    let mut labels = labels_of(v);

    let roles: Vec<GitlabLabelRole> = labels.iter().filter_map(|l| cfg.label_role(l)).collect();
    if roles.contains(&GitlabLabelRole::Ignore) {
        return None;
    }
    let extra = match roles.first() {
        Some(GitlabLabelRole::Bug) => Some("bug"),
        Some(GitlabLabelRole::Chore) => Some("chore"),
        _ => None,
    };
    if let Some(l) = extra {
        if !labels.iter().any(|x| ct_core::same_label(x, l)) {
            labels.push(l.to_string());
        }
    }
    let epic = labels.iter().any(|l| cfg.is_epic_label(l));

    let mut meta: Vec<IssueMeta> = Vec::new();
    let mut push = |field: &str, label: &str, value: String| {
        if !value.trim().is_empty() {
            meta.push(IssueMeta {
                field: field.to_string(),
                label: label.to_string(),
                value,
            });
        }
    };
    push(
        "state",
        "Situação",
        if state == "open" { "Aberta" } else { "Fechada" }.to_string(),
    );
    push(
        "milestone",
        "Milestone",
        v.pointer("/milestone/title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
    );
    push("assignees", "Responsável", assignee_names(v));

    Some(IssueRow {
        gh_number: number,
        title,
        state: state.to_string(),
        labels,
        parent_number: hierarchy.parent.filter(|p| *p != number),
        has_sub_issues: epic || !hierarchy.children.is_empty(),
        url: v
            .get("web_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        updated_at: v
            .get("updated_at")
            .and_then(Value::as_str)
            .and_then(ct_core::parse_iso8601)
            .unwrap_or(0),
        sprints: Vec::new(),
        meta,
        assignees: assignee_ids(v),
        body_hash: Some(ct_core::body_hash(&description_markdown(v))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{api_issue, FakeGlab};
    use serde_json::json;

    const HOST: &str = "git.exemplo.test";
    const PATH: &str = "grupo/projeto/app";

    fn cfg() -> GitlabTrackerConfig {
        GitlabTrackerConfig {
            path: PATH.into(),
            label_map: [
                ("bug".to_string(), GitlabLabelRole::Bug),
                ("manutenção".to_string(), GitlabLabelRole::Chore),
                ("interna".to_string(), GitlabLabelRole::Ignore),
            ]
            .into(),
            ..GitlabTrackerConfig::default()
        }
    }

    fn no_hierarchy() -> Hierarchy {
        Hierarchy::default()
    }

    #[test]
    fn issue_aberta_vira_linha_do_espelho() {
        let mut v = api_issue(HOST, PATH, 7, "opened", &["frontend"]);
        v["description"] = json!("# Título\r\n\r\nTexto em **Markdown**.\r\n");
        v["milestone"] = json!({ "id": 3, "title": "Marco 1" });
        v["assignees"] = json!([
            { "id": 1, "username": "fulano", "name": "Fulano da Silva" },
            { "id": 2, "username": "Beltrana", "name": "Beltrana" },
            { "id": 1, "username": "FULANO", "name": "Fulano da Silva" },
        ]);
        let r = issue_row(&v, &no_hierarchy(), &cfg()).unwrap();
        assert_eq!(r.gh_number, 7, "o iid, não o id global");
        assert_eq!(r.title, "Issue 7");
        assert_eq!(r.state, "open");
        assert_eq!(r.labels, vec!["frontend"]);
        assert_eq!(r.parent_number, None);
        assert!(!r.has_sub_issues);
        assert_eq!(r.url, format!("https://{HOST}/{PATH}/-/issues/7"));
        assert_eq!(
            r.updated_at,
            ct_core::parse_iso8601("2026-10-28T13:15:30.123Z").unwrap()
        );
        assert_eq!(r.assignees, vec!["fulano", "Beltrana"]);
        let meta: Vec<(&str, &str)> = r
            .meta
            .iter()
            .map(|m| (m.label.as_str(), m.value.as_str()))
            .collect();
        assert_eq!(
            meta,
            vec![
                ("Situação", "Aberta"),
                ("Milestone", "Marco 1"),
                ("Responsável", "Fulano da Silva, Beltrana"),
            ]
        );
        assert_eq!(
            description_markdown(&v),
            "# Título\n\nTexto em **Markdown**."
        );
        assert_eq!(
            r.body_hash.as_deref(),
            Some(ct_core::body_hash("# Título\n\nTexto em **Markdown**.").as_str())
        );
    }

    #[test]
    fn issue_fechada_sem_milestone_nem_responsavel() {
        let v = api_issue(HOST, PATH, 8, "closed", &[]);
        let r = issue_row(&v, &no_hierarchy(), &cfg()).unwrap();
        assert_eq!(r.state, "closed");
        assert!(r.assignees.is_empty());
        assert_eq!(r.meta.len(), 1);
        assert_eq!(r.meta[0].value, "Fechada");
        // Sem descrição: hash do texto vazio, não `None`.
        assert_eq!(
            r.body_hash.as_deref(),
            Some(ct_core::body_hash("").as_str())
        );
        assert_eq!(description_markdown(&v), "");
    }

    #[test]
    fn papel_vem_das_labels_do_cadastro() {
        let c = cfg();
        let bug = issue_row(
            &api_issue(HOST, PATH, 1, "opened", &["Bug", "api"]),
            &no_hierarchy(),
            &c,
        )
        .unwrap();
        assert_eq!(bug.labels, vec!["Bug", "api"], "a label já é a do papel");

        let chore = issue_row(
            &api_issue(HOST, PATH, 2, "opened", &["MANUTENÇÃO"]),
            &no_hierarchy(),
            &c,
        )
        .unwrap();
        assert_eq!(chore.labels, vec!["MANUTENÇÃO", "chore"]);

        // `ignore` tira a issue do espelho, mesmo junto de outro papel.
        for labels in [&["interna"][..], &["bug", "interna"][..]] {
            assert!(
                issue_row(
                    &api_issue(HOST, PATH, 3, "opened", labels),
                    &no_hierarchy(),
                    &c
                )
                .is_none(),
                "{labels:?}"
            );
        }

        // Sem entrada no mapa, a label não muda nada.
        let plain = issue_row(
            &api_issue(HOST, PATH, 4, "opened", &["outra"]),
            &no_hierarchy(),
            &GitlabTrackerConfig::default(),
        )
        .unwrap();
        assert_eq!(plain.labels, vec!["outra"]);
    }

    #[test]
    fn labels_como_objetos_e_repetidas() {
        let mut v = api_issue(HOST, PATH, 5, "opened", &[]);
        v["labels"] = json!([{ "name": "bug" }, "Bug", " ", "api"]);
        let r = issue_row(&v, &no_hierarchy(), &cfg()).unwrap();
        assert_eq!(r.labels, vec!["bug", "api"]);
    }

    #[test]
    fn epico_e_sub_issues_pela_hierarquia() {
        let c = cfg();
        // Épico: label de épico e filhos.
        let epic = api_issue(HOST, PATH, 10, "opened", &["epic"]);
        let h = Hierarchy {
            parent: None,
            children: vec![11, 12],
        };
        let r = issue_row(&epic, &h, &c).unwrap();
        assert!(r.has_sub_issues);
        assert_eq!(r.parent_number, None);

        // Filha: o pai da hierarquia vira `parent_number`.
        let child = api_issue(HOST, PATH, 11, "closed", &[]);
        let h = Hierarchy {
            parent: Some(10),
            children: vec![],
        };
        let r = issue_row(&child, &h, &c).unwrap();
        assert_eq!(r.parent_number, Some(10));
        assert!(!r.has_sub_issues);

        // Épico sem filhos lidos ainda tem sub-issues; issue comum com
        // filhos também (a tarefa que ganhou itens).
        assert!(
            issue_row(&epic, &no_hierarchy(), &c)
                .unwrap()
                .has_sub_issues
        );
        let parent_task = api_issue(HOST, PATH, 13, "opened", &[]);
        let h = Hierarchy {
            parent: None,
            children: vec![14],
        };
        assert!(issue_row(&parent_task, &h, &c).unwrap().has_sub_issues);

        // Ninguém é pai de si mesmo.
        let h = Hierarchy {
            parent: Some(13),
            children: vec![],
        };
        assert_eq!(issue_row(&parent_task, &h, &c).unwrap().parent_number, None);
    }

    #[test]
    fn objeto_incompleto_ou_estado_desconhecido() {
        let c = cfg();
        let h = no_hierarchy();
        assert!(issue_row(&json!({ "iid": 1, "title": "x" }), &h, &c).is_none());
        assert!(issue_row(&json!({ "state": "opened", "title": "x" }), &h, &c).is_none());
        assert!(issue_row(&json!({ "iid": 1, "state": "opened" }), &h, &c).is_none());
        let mut v = api_issue(HOST, PATH, 1, "opened", &[]);
        v["state"] = json!("locked");
        assert!(issue_row(&v, &h, &c).is_none());
        assert_eq!(issue_state("opened"), Some("open"));
        assert_eq!(issue_state("closed"), Some("closed"));
    }

    #[test]
    fn data_do_updated_after() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        let ms = ct_core::parse_iso8601("2026-10-28T13:15:30Z").unwrap();
        assert_eq!(iso_utc(ms), "2026-10-28T13:15:30Z");
        let q = IssueQuery {
            updated_after: Some(ms),
            labels: vec!["a b".into(), "c".into()],
            milestone: " Marco 1 ".into(),
            limit: None,
        };
        let s = q.query_string(2);
        assert!(s.contains("&page=2"), "{s}");
        assert!(s.contains("&sort=asc"), "{s}");
        assert!(s.contains("&updated_after=2026-10-28T13%3A15%3A30Z"), "{s}");
        assert!(s.contains("&labels=a%20b%2Cc"), "{s}");
        assert!(s.ends_with("&milestone=Marco%201"), "{s}");
        let latest = IssueQuery {
            limit: Some(5),
            ..IssueQuery::default()
        };
        assert!(latest.query_string(1).contains("&sort=desc"));
    }

    fn glab(f: &FakeGlab) -> Glab {
        Glab::new(f.bin().to_str().unwrap(), HOST)
    }

    #[test]
    fn listagem_pagina_ate_vir_pagina_menor() {
        let d = tempfile::tempdir().unwrap();
        let f = FakeGlab::new(d.path(), HOST, "tok");
        let g = glab(&f);
        let t = Secret::new("tok");
        assert!(g
            .list_issues(&t, PATH, &IssueQuery::default())
            .unwrap()
            .is_empty());

        let all: Vec<Value> = (1..=230)
            .map(|n| api_issue(HOST, PATH, n, "opened", &[]))
            .collect();
        f.set_issues(&all);
        f.clear_calls();
        let got = g.list_issues(&t, PATH, &IssueQuery::default()).unwrap();
        assert_eq!(got.len(), 230);
        assert_eq!(got[0]["iid"], 1);
        assert_eq!(got[229]["iid"], 230);
        let calls = f.calls();
        assert_eq!(calls.len(), 3, "100 + 100 + 30");
        assert!(
            calls[0].contains("\tapi\tprojects/grupo%2Fprojeto%2Fapp/issues?scope=all&state=all")
        );
        assert!(calls[0].contains("&per_page=100&page=1"));
        assert!(calls[2].contains("&page=3"));
        assert!(calls.iter().all(|c| c.contains("token=ok")));

        // Com o limite, as mais recentes (ordem decrescente) e uma página
        // só quando ela basta.
        f.clear_calls();
        let q = IssueQuery {
            limit: Some(40),
            labels: vec!["frontend".into()],
            milestone: "Marco 1".into(),
            updated_after: Some(1_000_000_000_000),
        };
        let got = g.list_issues(&t, PATH, &q).unwrap();
        assert_eq!(got.len(), 40);
        let calls = f.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains("&sort=desc"));
        assert!(calls[0].contains("&updated_after=2001-09-09T01%3A46%3A40Z"));
        assert!(calls[0].contains("&labels=frontend&milestone=Marco%201"));
    }

    #[test]
    fn listagem_para_na_pagina_cheia_so_com_o_limite() {
        let d = tempfile::tempdir().unwrap();
        let f = FakeGlab::new(d.path(), HOST, "tok");
        let all: Vec<Value> = (1..=100)
            .map(|n| api_issue(HOST, PATH, n, "opened", &[]))
            .collect();
        f.set_issues(&all);
        let q = IssueQuery {
            limit: Some(100),
            ..IssueQuery::default()
        };
        let got = glab(&f).list_issues(&Secret::new("tok"), PATH, &q).unwrap();
        assert_eq!(got.len(), 100);
        assert_eq!(f.calls().len(), 1, "o limite já foi atingido");
    }

    #[test]
    fn listagem_respeita_o_prazo_total() {
        let d = tempfile::tempdir().unwrap();
        let f = FakeGlab::new(d.path(), HOST, "tok");
        let all: Vec<Value> = (1..=250)
            .map(|n| api_issue(HOST, PATH, n, "opened", &[]))
            .collect();
        f.set_issues(&all);
        f.set_sleep(Some(1));
        let e = glab(&f)
            .list_issues_within(
                &Secret::new("tok"),
                PATH,
                &IssueQuery::default(),
                Duration::from_millis(500),
            )
            .unwrap_err();
        assert!(matches!(e, GitlabError::Timeout(_)), "{e:?}");
        assert_eq!(f.calls().len(), 1, "a segunda página nem começa");
    }

    #[test]
    fn erros_de_autenticacao_viram_unauthorized() {
        let d = tempfile::tempdir().unwrap();
        let f = FakeGlab::new(d.path(), HOST, "tok");
        let g = glab(&f);
        let errado = Secret::new("errado");
        let q = IssueQuery::default();
        assert_eq!(
            g.list_issues(&errado, PATH, &q).unwrap_err(),
            GitlabError::Unauthorized
        );
        assert_eq!(
            g.issue(&errado, PATH, 1).unwrap_err(),
            GitlabError::Unauthorized
        );
        assert_eq!(
            g.hierarchy(&errado, PATH, 1).unwrap_err(),
            GitlabError::Unauthorized
        );
        // Token certo, mas o GitLab o recusa (revogado, expirado).
        f.fail_401(true);
        let t = Secret::new("tok");
        assert_eq!(
            g.list_issues(&t, PATH, &q).unwrap_err(),
            GitlabError::Unauthorized
        );
        assert_eq!(
            g.hierarchy(&t, PATH, 1).unwrap_err(),
            GitlabError::Unauthorized
        );
        f.fail_401(false);
        // O host trocado também é 401, como no glab.
        let g = Glab::new(f.bin().to_str().unwrap(), "outro.exemplo.test");
        assert_eq!(
            g.list_issues(&t, PATH, &q).unwrap_err(),
            GitlabError::Unauthorized
        );
    }

    #[test]
    fn le_uma_issue_e_a_falta_e_missing() {
        let d = tempfile::tempdir().unwrap();
        let f = FakeGlab::new(d.path(), HOST, "tok");
        let g = glab(&f);
        let t = Secret::new("tok");
        let mut v = api_issue(HOST, PATH, 7, "opened", &["bug"]);
        v["description"] = json!("Corpo");
        f.set_issue(&v);
        let got = g.issue(&t, PATH, 7).unwrap();
        assert_eq!(got["iid"], 7);
        assert_eq!(description_markdown(&got), "Corpo");
        assert!(f
            .calls()
            .last()
            .unwrap()
            .contains("\tapi\tprojects/grupo%2Fprojeto%2Fapp/issues/7\t--hostname\t"));
        assert!(matches!(
            g.issue(&t, PATH, 8).unwrap_err(),
            GitlabError::Missing(_)
        ));
    }

    #[test]
    fn hierarquia_de_work_items() {
        let d = tempfile::tempdir().unwrap();
        let f = FakeGlab::new(d.path(), HOST, "tok");
        let g = glab(&f);
        let t = Secret::new("tok");

        // Sem item de work item: sem pai nem filhos.
        assert_eq!(g.hierarchy(&t, PATH, 1).unwrap(), Hierarchy::default());

        f.set_hierarchy(HOST, PATH, 10, None, &[11, 12, 11]);
        assert_eq!(
            g.hierarchy(&t, PATH, 10).unwrap(),
            Hierarchy {
                parent: None,
                children: vec![11, 12]
            }
        );
        let call = f.calls().pop().unwrap();
        assert!(call.contains("\tapi\tgraphql\t--hostname\t"), "{call}");
        assert!(call.contains("\t-f\tquery=query { project(fullPath: \"grupo/projeto/app\")"));
        assert!(call.contains("workItems(iid: \"10\")"));
        assert!(call.contains("token=ok"));

        f.set_hierarchy(HOST, PATH, 11, Some(10), &[]);
        assert_eq!(
            g.hierarchy(&t, PATH, 11).unwrap(),
            Hierarchy {
                parent: Some(10),
                children: vec![]
            }
        );
    }

    #[test]
    fn hierarquia_ignora_itens_de_outro_projeto_e_erros_do_graphql() {
        let d = tempfile::tempdir().unwrap();
        let f = FakeGlab::new(d.path(), HOST, "tok");
        let g = glab(&f);
        let t = Secret::new("tok");
        // Filho e pai de outro projeto: o `iid` deles não é deste.
        f.set_hierarchy_raw(
            20,
            json!({ "data": { "project": { "workItems": { "nodes": [{ "widgets": [
                { "type": "ASSIGNEES" },
                { "type": "HIERARCHY",
                  "parent": { "iid": "5", "webUrl": format!("https://{HOST}/grupo/outro/-/issues/5") },
                  "children": {
                    "nodes": [
                        { "iid": "21", "webUrl": format!("https://{HOST}/grupo/projeto/app/-/issues/21") },
                        { "iid": "22", "webUrl": format!("https://{HOST}/grupo/outro/-/issues/22") },
                        { "iid": "20", "webUrl": format!("https://{HOST}/grupo/projeto/app/-/issues/20") },
                    ],
                    "pageInfo": { "hasNextPage": false, "endCursor": null }
                  } }
            ] }] } } } }),
        );
        assert_eq!(
            g.hierarchy(&t, PATH, 20).unwrap(),
            Hierarchy {
                parent: None,
                children: vec![21]
            }
        );

        f.set_hierarchy_raw(
            30,
            json!({ "errors": [{ "message": "Field 'workItems' doesn't exist" }] }),
        );
        let e = g.hierarchy(&t, PATH, 30).unwrap_err();
        assert!(
            matches!(&e, GitlabError::Failed(m) if m.contains("doesn't exist")),
            "{e:?}"
        );
    }

    #[test]
    fn hierarquia_pagina_os_filhos() {
        let d = tempfile::tempdir().unwrap();
        let f = FakeGlab::new(d.path(), HOST, "tok");
        let g = glab(&f);
        let t = Secret::new("tok");
        let page = |iids: &[i64], next: Option<&str>| {
            json!({ "data": { "project": { "workItems": { "nodes": [{ "widgets": [{
                "type": "HIERARCHY",
                "parent": null,
                "children": {
                    "nodes": iids.iter().map(|i| json!({ "iid": i.to_string() })).collect::<Vec<_>>(),
                    "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next }
                }
            }] }] } } } })
        };
        f.set_hierarchy_pages(40, &[page(&[41, 42], Some("c1")), page(&[43], None)]);
        let h = g.hierarchy(&t, PATH, 40).unwrap();
        assert_eq!(h.children, vec![41, 42, 43]);
        let calls = f.calls();
        let graph: Vec<_> = calls.iter().filter(|c| c.contains("graphql")).collect();
        assert_eq!(graph.len(), 2);
        assert!(!graph[0].contains("after:"));
        assert!(graph[1].contains("after: \"c1\""), "{}", graph[1]);
    }
}
