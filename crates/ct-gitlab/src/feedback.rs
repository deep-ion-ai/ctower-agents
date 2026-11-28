//! Pipeline e discussões do MR (#134, épico #136), no formato do espelho do
//! GitHub (#129, #130): os jobs do pipeline do head viram [`PrCheck`], as
//! discussões não resolvidas viram [`ReviewThread`] e os revisores que
//! pediram mudanças viram [`ChangesRequest`]. Tudo pelo `glab api`, com as
//! credenciais do sync do projeto. O fim do log de um job vem do `trace`,
//! sob demanda.
//!
//! Confiança: o GitLab não tem `authorAssociation`. O nível do autor no
//! projeto (`members/all/:user_id`, com os herdados do grupo) vira a
//! associação: `OWNER` (50 ou mais), `MEMBER` (40, maintainer),
//! `COLLABORATOR` (30, developer) e `NONE` para quem está abaixo de
//! developer ou não é membro, que fica marcado como externo.

use crate::cli::parse_json;
use crate::{encode, GitlabError, Glab};
use ct_ledger::{is_external_association, ChangesRequest, CheckSource, PrCheck, ReviewThread};
use ct_proc::Secret;
use serde_json::Value;
use std::collections::HashMap;

/// Itens por página nas listagens do feedback (`--paginate` segue as
/// próximas).
const PER_PAGE: usize = 100;
/// Teto do log inteiro de um job lido pelo `trace` (o glab não pede só o
/// fim): passou disso, a leitura falha em vez de encher a memória.
pub const TRACE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Conclusão do job no vocabulário do check run do GitHub; `None` = ainda
/// não terminou. Falha com `allow_failure` não reprova (`neutral`); job
/// manual que bloqueia o pipeline pede ação (`action_required`), o manual
/// opcional fica como pulado.
pub fn job_conclusion(status: &str, allow_failure: bool) -> Option<String> {
    let c = match status {
        "success" => "success",
        "failed" if allow_failure => "neutral",
        "failed" => "failure",
        "canceled" | "canceling" => "cancelled",
        "skipped" => "skipped",
        "manual" if allow_failure => "skipped",
        "manual" => "action_required",
        // created, pending, running, preparing, scheduled,
        // waiting_for_resource, waiting_for_callback...
        _ => return None,
    };
    Some(c.to_string())
}

/// Job da API (`pipelines/:id/jobs`) → check do espelho, com o id do job
/// no `job_id` (o log vem de `jobs/:id/trace`). `None` para objeto
/// incompleto.
pub fn job_check(v: &Value) -> Option<PrCheck> {
    let status = v.get("status")?.as_str()?;
    let allow_failure = v
        .get("allow_failure")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(PrCheck {
        name: v.get("name")?.as_str()?.to_string(),
        source: CheckSource::CheckRun,
        conclusion: job_conclusion(status, allow_failure),
        url: v.get("web_url").and_then(Value::as_str).map(String::from),
        job_id: Some(v.get("id")?.as_i64()?),
    })
}

/// O pipeline do head do MR: o mais novo (maior id) da lista do
/// `merge_requests/:iid/pipelines` com o `sha` do MR. Sem nenhum com esse
/// SHA, o mais novo de merged results ou merge train
/// (`refs/merge-requests/:iid/merge` ou `/train`), que roda num commit de
/// merge com outro SHA, desde que mais novo que qualquer pipeline do
/// branch (senão é de um head anterior). `None` = nenhum pipeline do head
/// ainda.
pub fn pick_pipeline(pipelines: &[Value], iid: i64, sha: &str) -> Option<i64> {
    let id = |p: &Value| p.get("id").and_then(Value::as_i64);
    let of_head = pipelines
        .iter()
        .filter(|p| p.get("sha").and_then(Value::as_str) == Some(sha))
        .filter_map(id)
        .max();
    if of_head.is_some() {
        return of_head;
    }
    let merge = format!("refs/merge-requests/{iid}/merge");
    let train = format!("refs/merge-requests/{iid}/train");
    let is_merge = |p: &Value| {
        p.get("ref")
            .and_then(Value::as_str)
            .is_some_and(|r| r == merge || r == train)
    };
    let newest_merge = pipelines
        .iter()
        .filter(|p| is_merge(p))
        .filter_map(id)
        .max()?;
    let newest_branch = pipelines
        .iter()
        .filter(|p| !is_merge(p))
        .filter_map(id)
        .max();
    (newest_branch < Some(newest_merge)).then_some(newest_merge)
}

/// Nível de acesso no projeto → associação no vocabulário do GitHub;
/// `None` = não é membro.
pub fn access_association(level: Option<i64>) -> &'static str {
    match level {
        Some(l) if l >= 50 => "OWNER",
        Some(l) if l >= 40 => "MEMBER",
        Some(l) if l >= 30 => "COLLABORATOR",
        _ => "NONE",
    }
}

fn str_at<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr).and_then(Value::as_str)
}

fn time_at(v: &Value, ptr: &str) -> i64 {
    str_at(v, ptr).and_then(ct_core::parse_iso8601).unwrap_or(0)
}

/// Notas de gente (sem as de sistema) da discussão.
fn human_notes(v: &Value) -> Vec<&Value> {
    v.get("notes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|n| n.get("system").and_then(Value::as_bool) != Some(true))
                .collect()
        })
        .unwrap_or_default()
}

/// A discussão ainda está aberta: alguma nota resolvível não resolvida.
pub fn discussion_unresolved(v: &Value) -> bool {
    human_notes(v).iter().any(|n| {
        n.get("resolvable").and_then(Value::as_bool) == Some(true)
            && n.get("resolved").and_then(Value::as_bool) != Some(true)
    })
}

/// Id do autor da primeira nota de gente da discussão.
pub fn discussion_author_id(v: &Value) -> Option<i64> {
    human_notes(v)
        .first()
        .and_then(|n| n.pointer("/author/id"))
        .and_then(Value::as_i64)
}

/// Discussão da API (`merge_requests/:iid/discussions`) → thread do
/// espelho, pela primeira nota. Só as não resolvidas; `None` para as
/// resolvidas, as de sistema e as que não são resolvíveis (comentário
/// solto). `mr_url` é o `web_url` do MR (o link vai à nota);
/// `association`, a do autor ([`access_association`]).
pub fn discussion_thread(v: &Value, mr_url: &str, association: &str) -> Option<ReviewThread> {
    if !discussion_unresolved(v) {
        return None;
    }
    let notes = human_notes(v);
    let first = notes.first()?;
    let pos = first.get("position").filter(|p| !p.is_null());
    let path = pos
        .and_then(|p| {
            str_at(p, "/new_path")
                .filter(|s| !s.is_empty())
                .or_else(|| str_at(p, "/old_path"))
        })
        .unwrap_or_default()
        .to_string();
    let line = pos.and_then(|p| {
        p.get("new_line")
            .and_then(Value::as_i64)
            .or_else(|| p.get("old_line").and_then(Value::as_i64))
    });
    let note_id = first.get("id").and_then(Value::as_i64);
    Some(ReviewThread {
        id: v.get("id")?.as_str()?.to_string(),
        path,
        line,
        // O `position.head_sha` da nota muda a cada push, mesmo sem mexer
        // nas linhas comentadas: não diz se o trecho mudou (#134).
        outdated: false,
        author: str_at(first, "/author/username")
            .unwrap_or("ghost")
            .to_string(),
        author_association: association.to_string(),
        external: is_external_association(association),
        body: first
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        url: match note_id {
            Some(id) if !mr_url.is_empty() => format!("{mr_url}#note_{id}"),
            _ => mr_url.to_string(),
        },
        replies: notes.len().saturating_sub(1) as i64,
        created_at: time_at(first, "/created_at"),
    })
}

/// Revisor (`merge_requests/:iid/reviewers`) com `requested_changes` →
/// pedido de mudança do espelho (sem corpo: os comentários vêm nas
/// discussões). `None` para os outros estados.
pub fn reviewer_changes(v: &Value, mr_url: &str, association: &str) -> Option<ChangesRequest> {
    if v.get("state").and_then(Value::as_str) != Some("requested_changes") {
        return None;
    }
    let id = v.pointer("/user/id").and_then(Value::as_i64)?;
    Some(ChangesRequest {
        id: format!("reviewer:{id}"),
        author: str_at(v, "/user/username").unwrap_or("ghost").to_string(),
        author_association: association.to_string(),
        external: is_external_association(association),
        body: String::new(),
        url: mr_url.to_string(),
        submitted_at: time_at(v, "/created_at"),
    })
}

/// Saída do `glab api --paginate` de uma lista: uma ou mais listas JSON em
/// sequência, juntadas.
fn parse_pages(out: &str) -> Result<Vec<Value>, GitlabError> {
    let mut all = Vec::new();
    for v in serde_json::Deserializer::from_str(out.trim()).into_iter::<Value>() {
        match v.map_err(|e| GitlabError::Parse(e.to_string()))? {
            Value::Array(a) => all.extend(a),
            Value::Null => {}
            _ => return Err(GitlabError::Parse("a resposta não é uma lista".into())),
        }
    }
    Ok(all)
}

/// Fim de `s` com no máximo `max` bytes, a partir do começo de uma linha
/// quando corta.
pub fn tail_lines(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    let cut = &s[start..];
    // O corte já começa numa linha: nada a pular.
    if s.as_bytes()[start - 1] == b'\n' {
        return cut.to_string();
    }
    match cut.find('\n') {
        Some(nl) if nl + 1 < cut.len() => cut[nl + 1..].to_string(),
        // A última linha sozinha passa do teto: fica o fim dela.
        _ => cut.to_string(),
    }
}

/// Threads e pedidos de mudança de um MR.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MrReviews {
    pub threads: Vec<ReviewThread>,
    pub changes_requested: Vec<ChangesRequest>,
}

/// Associação dos autores já consultados (por id do usuário), para não
/// repetir a chamada no mesmo ciclo.
pub type Associations = HashMap<i64, &'static str>;

impl Glab {
    fn list(&self, token: &Secret, endpoint: &str) -> Result<Vec<Value>, GitlabError> {
        let sep = if endpoint.contains('?') { '&' } else { '?' };
        let ep = format!("{endpoint}{sep}per_page={PER_PAGE}");
        parse_pages(&self.api(token, &ep, &["--paginate"])?)
    }

    /// Checks do head do MR `iid`: os jobs do pipeline mais novo do `sha`,
    /// na ordem em que foram criados (os reexecutados ficam só na última
    /// tentativa, como a API manda). Sem pipeline para o SHA, vazio.
    pub fn mr_checks(
        &self,
        token: &Secret,
        path: &str,
        iid: i64,
        sha: &str,
    ) -> Result<Vec<PrCheck>, GitlabError> {
        let p = encode(path);
        let pipelines = self.list(
            token,
            &format!("projects/{p}/merge_requests/{iid}/pipelines"),
        )?;
        let Some(pipeline) = pick_pipeline(&pipelines, iid, sha) else {
            return Ok(Vec::new());
        };
        let mut jobs = self.list(token, &format!("projects/{p}/pipelines/{pipeline}/jobs"))?;
        jobs.sort_by_key(|j| j.get("id").and_then(Value::as_i64).unwrap_or(0));
        Ok(jobs.iter().filter_map(job_check).collect())
    }

    /// Associação do usuário `user_id` no projeto, pelo nível de acesso
    /// (com os herdados). Fora do projeto (404) ou sem permissão para ver
    /// os membros (403), `NONE`: na dúvida, externo.
    pub fn association(
        &self,
        token: &Secret,
        path: &str,
        user_id: i64,
        cache: &mut Associations,
    ) -> Result<&'static str, GitlabError> {
        if let Some(a) = cache.get(&user_id) {
            return Ok(a);
        }
        let ep = format!("projects/{}/members/all/{user_id}", encode(path));
        let level = match self.api(token, &ep, &[]) {
            Ok(out) => parse_json(&out)?
                .get("access_level")
                .and_then(Value::as_i64),
            Err(GitlabError::Missing(_) | GitlabError::Forbidden(_)) => None,
            Err(e) => return Err(e),
        };
        let a = access_association(level);
        cache.insert(user_id, a);
        Ok(a)
    }

    /// Discussões não resolvidas e revisores que pediram mudanças no MR
    /// `iid`. `mr_url` é o `web_url` do MR. Um GitLab sem o
    /// estado do revisor (404 no `reviewers`) dá só as discussões.
    pub fn mr_reviews(
        &self,
        token: &Secret,
        path: &str,
        iid: i64,
        mr_url: &str,
        cache: &mut Associations,
    ) -> Result<MrReviews, GitlabError> {
        let p = encode(path);
        let discussions = self.list(
            token,
            &format!("projects/{p}/merge_requests/{iid}/discussions"),
        )?;
        let mut out = MrReviews::default();
        for d in discussions.iter().filter(|d| discussion_unresolved(d)) {
            let association = match discussion_author_id(d) {
                Some(id) => self.association(token, path, id, cache)?,
                None => "NONE",
            };
            out.threads
                .extend(discussion_thread(d, mr_url, association));
        }
        out.threads.sort_by_key(|t| t.created_at);
        let reviewers = match self.api(
            token,
            &format!("projects/{p}/merge_requests/{iid}/reviewers"),
            &[],
        ) {
            Ok(o) => parse_pages(&o)?,
            Err(GitlabError::Missing(_)) => Vec::new(),
            Err(e) => return Err(e),
        };
        for r in &reviewers {
            if r.get("state").and_then(Value::as_str) != Some("requested_changes") {
                continue;
            }
            let Some(id) = r.pointer("/user/id").and_then(Value::as_i64) else {
                continue;
            };
            let association = self.association(token, path, id, cache)?;
            out.changes_requested
                .extend(reviewer_changes(r, mr_url, association));
        }
        out.changes_requested.sort_by_key(|c| c.submitted_at);
        Ok(out)
    }

    /// Fim do log do job `job_id` (`jobs/:id/trace`), com no máximo
    /// `max_bytes`, a partir do começo de uma linha. `None` = o job não
    /// existe mais ou o token não alcança (404, 403).
    pub fn job_trace_tail(
        &self,
        token: &Secret,
        path: &str,
        job_id: i64,
        max_bytes: usize,
    ) -> Result<Option<String>, GitlabError> {
        let ep = format!("projects/{}/jobs/{job_id}/trace", encode(path));
        match self.api_with(token, &ep, &[], Some(TRACE_MAX_BYTES)) {
            Ok(out) => Ok(Some(tail_lines(&out, max_bytes))),
            Err(GitlabError::Missing(_) | GitlabError::Forbidden(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{api_discussion, api_job, FakeGlab};
    use ct_ledger::ChecksState;
    use serde_json::json;

    const HOST: &str = "git.exemplo.test";
    const PATH: &str = "grupo/projeto/app";
    const MR_URL: &str = "https://git.exemplo.test/grupo/projeto/app/-/merge_requests/3";

    #[test]
    fn conclusao_do_job() {
        for (status, allow, want) in [
            ("success", false, Some("success")),
            ("failed", false, Some("failure")),
            ("failed", true, Some("neutral")),
            ("canceled", false, Some("cancelled")),
            ("skipped", false, Some("skipped")),
            ("manual", true, Some("skipped")),
            ("manual", false, Some("action_required")),
            ("running", false, None),
            ("pending", false, None),
            ("created", false, None),
        ] {
            assert_eq!(
                job_conclusion(status, allow).as_deref(),
                want,
                "{status} {allow}"
            );
        }
        let c = job_check(&api_job(HOST, PATH, 77, "test", "failed")).unwrap();
        assert_eq!(c.job_id, Some(77));
        assert_eq!(c.state(), ChecksState::Failure);
        assert_eq!(c.source, CheckSource::CheckRun);
        assert!(c.url.unwrap().ends_with("/-/jobs/77"));
        assert!(job_check(&json!({ "id": 1 })).is_none());
    }

    #[test]
    fn pipeline_do_head_e_associacao() {
        let ps = [
            json!({ "id": 10, "sha": "aaa" }),
            json!({ "id": 12, "sha": "bbb" }),
            json!({ "id": 11, "sha": "bbb" }),
        ];
        assert_eq!(pick_pipeline(&ps, 7, "bbb"), Some(12));
        assert_eq!(pick_pipeline(&ps, 7, "ccc"), None);
        // Merged results: o pipeline roda no commit de merge, com outro SHA.
        let mr = [
            json!({ "id": 10, "sha": "aaa", "ref": "feat/x" }),
            json!({ "id": 13, "sha": "m1", "ref": "refs/merge-requests/7/merge" }),
        ];
        assert_eq!(pick_pipeline(&mr, 7, "bbb"), Some(13));
        assert_eq!(pick_pipeline(&mr, 8, "bbb"), None);
        // O de merge mais velho que o do branch é de um head anterior.
        let velho = [
            json!({ "id": 13, "sha": "m1", "ref": "refs/merge-requests/7/merge" }),
            json!({ "id": 14, "sha": "aaa", "ref": "feat/x" }),
        ];
        assert_eq!(pick_pipeline(&velho, 7, "bbb"), None);
        assert_eq!(access_association(Some(50)), "OWNER");
        assert_eq!(access_association(Some(40)), "MEMBER");
        assert_eq!(access_association(Some(30)), "COLLABORATOR");
        assert_eq!(access_association(Some(20)), "NONE");
        assert_eq!(access_association(None), "NONE");
        assert!(is_external_association(access_association(Some(20))));
        assert!(!is_external_association(access_association(Some(30))));
    }

    #[test]
    fn discussao_vira_thread() {
        let d = api_discussion("d1", 501, 7, "fulano", Some(("src/a.rs", 12)), "aaa", false);
        let t = discussion_thread(&d, MR_URL, "MEMBER").unwrap();
        assert_eq!(t.id, "d1");
        assert_eq!((t.path.as_str(), t.line), ("src/a.rs", Some(12)));
        assert!(!t.outdated && !t.external);
        assert_eq!(t.author, "fulano");
        assert_eq!(t.url, format!("{MR_URL}#note_501"));
        assert_eq!(t.replies, 0);
        assert!(t.created_at > 0);
        // Head novo: o `position.head_sha` da nota não diz se o trecho
        // mudou, então a thread não fica `outdated`.
        let t = discussion_thread(&d, MR_URL, "NONE").unwrap();
        assert!(!t.outdated && t.external);
        // Resolvida, ou só comentário solto (não resolvível): fora.
        let r = api_discussion("d2", 502, 7, "fulano", None, "aaa", true);
        assert!(discussion_thread(&r, MR_URL, "MEMBER").is_none());
        let mut solto = api_discussion("d3", 503, 7, "fulano", None, "aaa", false);
        solto["notes"][0]["resolvable"] = json!(false);
        assert!(discussion_thread(&solto, MR_URL, "MEMBER").is_none());
        // Discussão geral do MR (sem arquivo): caminho vazio, sem linha.
        let g = api_discussion("d4", 504, 7, "fulano", None, "aaa", false);
        let t = discussion_thread(&g, MR_URL, "MEMBER").unwrap();
        assert_eq!((t.path.as_str(), t.line, t.outdated), ("", None, false));
    }

    #[test]
    fn paginas_e_fim_do_log() {
        assert_eq!(parse_pages("[1,2]\n[3]").unwrap().len(), 3);
        assert_eq!(parse_pages("[1,2][3]").unwrap().len(), 3);
        assert!(parse_pages("").unwrap().is_empty());
        assert!(parse_pages("{}").is_err());
        assert_eq!(tail_lines("a\nb\nc\n", 100), "a\nb\nc\n");
        assert_eq!(tail_lines("aaaa\nbb\ncc\n", 6), "bb\ncc\n");
        assert_eq!(tail_lines("aaaa\nbb\ncc\n", 5), "cc\n");
        assert_eq!(tail_lines("aa\nbb\n", 3), "bb\n");
        assert_eq!(tail_lines("a\nbbbbbbbb\n", 4), "bbb\n");
        assert_eq!(tail_lines("ééé", 3), "é");
    }

    #[test]
    fn checks_reviews_e_log_pelo_glab() {
        let d = tempfile::tempdir().unwrap();
        let f = FakeGlab::new(d.path(), HOST, "tok");
        let g = Glab::new(f.bin().to_str().unwrap(), HOST);
        let t = Secret::new("tok");

        // Sem pipeline do SHA: sem checks.
        assert!(g.mr_checks(&t, PATH, 3, "bbb").unwrap().is_empty());
        f.set_pipelines(
            3,
            &[
                json!({ "id": 40, "sha": "aaa" }),
                json!({ "id": 41, "sha": "bbb" }),
            ],
        );
        f.set_jobs(
            41,
            &[
                api_job(HOST, PATH, 92, "test", "failed"),
                api_job(HOST, PATH, 91, "build", "success"),
            ],
        );
        f.set_jobs(40, &[api_job(HOST, PATH, 80, "velho", "failed")]);
        let checks = g.mr_checks(&t, PATH, 3, "bbb").unwrap();
        let names: Vec<_> = checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["build", "test"]);
        assert!(f.calls().iter().any(|c| c
            .contains("\tapi\tprojects/grupo%2Fprojeto%2Fapp/pipelines/41/jobs?per_page=100\t")
            && c.contains("\t--paginate\t")));

        f.set_discussions(
            3,
            &[
                api_discussion("d1", 501, 7, "fulano", Some(("src/a.rs", 12)), "bbb", false),
                api_discussion("d2", 502, 8, "beltrano", None, "bbb", false),
                api_discussion("d3", 503, 7, "fulano", None, "bbb", true),
            ],
        );
        f.set_member(7, 40);
        f.set_reviewers(
            3,
            &[
                json!({ "user": { "id": 7, "username": "fulano" }, "state": "requested_changes",
                        "created_at": "2026-11-01T10:00:00Z" }),
                json!({ "user": { "id": 9, "username": "ciclano" }, "state": "approved" }),
            ],
        );
        let mut cache = Associations::new();
        let r = g.mr_reviews(&t, PATH, 3, MR_URL, &mut cache).unwrap();
        assert_eq!(r.threads.len(), 2);
        let ext: Vec<_> = r
            .threads
            .iter()
            .map(|t| (t.author.as_str(), t.external))
            .collect();
        assert!(ext.contains(&("fulano", false)) && ext.contains(&("beltrano", true)));
        assert_eq!(r.changes_requested.len(), 1);
        assert_eq!(r.changes_requested[0].author, "fulano");
        // O membro 7 foi consultado uma vez só.
        let members = f
            .calls()
            .iter()
            .filter(|c| c.contains("/members/all/7\t"))
            .count();
        assert_eq!(members, 1);

        assert_eq!(g.job_trace_tail(&t, PATH, 92, 1024).unwrap(), None);
        f.set_trace(92, "linha 1\nlinha 2\nerro: falhou\n");
        assert_eq!(
            g.job_trace_tail(&t, PATH, 92, 1024).unwrap().as_deref(),
            Some("linha 1\nlinha 2\nerro: falhou\n")
        );
        assert_eq!(
            g.job_trace_tail(&t, PATH, 92, 14).unwrap().as_deref(),
            Some("erro: falhou\n")
        );
    }
}
