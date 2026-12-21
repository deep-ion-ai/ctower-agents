//! `glab` falso para testes (spec §12): script que entra pelo `glab_bin` do
//! `config.toml`, como o `jira` falso entra pelo `jira_bin`.
//!
//! Tudo fica em `<dir>/glab-fake/`:
//! - `glab-calls`: uma linha por chamada, `argv` separado por tab, mais
//!   `token=ok|outra|ausente` (o token em si nunca é gravado) e
//!   `host=<GITLAB_HOST>|ausente`;
//! - `mrs/<branch>.json`: a resposta do `mr list -s <branch> -F json` (sem o
//!   arquivo, `[]`);
//! - `branches/<branch codificada>.json`: a branch do `glab api
//!   projects/<p>/repository/branches/<b>` (sem o arquivo, 404). O `DELETE`
//!   apaga o arquivo e registra o caminho em `deletes`, menos com
//!   `branches/<branch codificada>.protected` (branch protegida: 403);
//! - `mr/<iid>.json`: o `glab api projects/<p>/merge_requests/<iid>`;
//! - feedback do MR (#134): `pipelines/<iid>.json`
//!   (`merge_requests/<iid>/pipelines`), `jobs/<pipeline>.json`
//!   (`pipelines/<id>/jobs`), `discussions/<iid>.json`, `reviewers/<iid>.json`
//!   (sem o arquivo, `[]`), `members/<user>.json` (`members/all/<user>`; sem
//!   o arquivo, 404) e `trace/<job>.txt` (`jobs/<id>/trace`; sem o arquivo,
//!   404). A query (`?per_page=`) e o `--paginate` são ignorados;
//! - issues do rastreador (#462): `issues/<página>.json`
//!   (`projects/<p>/issues?…&page=<n>`, 100 por página, sem o arquivo `[]`;
//!   os filtros da query só ficam em `glab-calls`), `issue/<iid>.json`
//!   (`projects/<p>/issues/<iid>`; sem o arquivo, 404) e
//!   `hierarchy/<iid>.json` (a resposta do `api graphql` com o `workItems(iid:
//!   "<iid>")`; com `after: "<cursor>"`, `hierarchy/<iid>.after-<cursor>.json`;
//!   sem o arquivo, nenhum item);
//! - escopos do token (#463): `scopes.json` (`personal_access_tokens/self`;
//!   sem o arquivo, `["api"]`; com `scopes-404`, 404);
//! - falha de uma issue (#463): `hierarchy/<iid>.fail` e `issue/<iid>.fail`
//!   dão o 500 do GitLab na leitura da hierarquia e da issue;
//! - falhas por arquivo: `fail-401` (o GitLab recusa o token),
//!   `echo-token` (o erro ecoa o token, para conferir a redação) e `sleep`
//!   (segundos antes de responder, para o prazo).
//!
//! Os comandos que falam com o GitLab só respondem com `GITLAB_TOKEN` igual
//! ao esperado e `GITLAB_HOST` igual ao host da conexão; senão, dão o 401
//! do glab.

use crate::encode;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub struct FakeGlab {
    dir: PathBuf,
    bin: PathBuf,
}

impl FakeGlab {
    /// Cria o script em `<dir>/glab-fake/glab`, esperando o host `host` e o
    /// token `token`.
    pub fn new(dir: &Path, host: &str, token: &str) -> Self {
        let dir = dir.join("glab-fake");
        for d in [
            "mrs",
            "branches",
            "mr",
            "pipelines",
            "jobs",
            "discussions",
            "reviewers",
            "members",
            "trace",
            "issues",
            "issue",
            "hierarchy",
        ] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("token"), token).unwrap();
        std::fs::write(dir.join("host"), host).unwrap();
        let bin = dir.join("glab");
        write_exec(&bin, &script(&dir));
        FakeGlab { dir, bin }
    }

    pub fn bin(&self) -> &Path {
        &self.bin
    }

    /// Os MRs do `mr list` da branch.
    pub fn set_mrs(&self, branch: &str, mrs: &[Value]) {
        let f = self.dir.join("mrs").join(format!("{branch}.json"));
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, Value::Array(mrs.to_vec()).to_string()).unwrap();
    }

    /// O MR no `glab api projects/<p>/merge_requests/<iid>`.
    pub fn set_mr(&self, mr: &Value) {
        let iid = mr["iid"].as_i64().expect("MR sem iid");
        std::fs::write(
            self.dir.join("mr").join(format!("{iid}.json")),
            mr.to_string(),
        )
        .unwrap();
    }

    /// As issues do projeto, na ordem em que a listagem as devolve, em
    /// páginas de [`crate::PAGE_SIZE`]. Os filtros da query não valem aqui.
    pub fn set_issues(&self, issues: &[Value]) {
        let dir = self.dir.join("issues");
        for e in std::fs::read_dir(&dir).unwrap() {
            std::fs::remove_file(e.unwrap().path()).unwrap();
        }
        for (i, page) in issues.chunks(crate::PAGE_SIZE).enumerate() {
            std::fs::write(
                dir.join(format!("{}.json", i + 1)),
                Value::Array(page.to_vec()).to_string(),
            )
            .unwrap();
        }
    }

    /// A issue no `glab api projects/<p>/issues/<iid>`.
    pub fn set_issue(&self, issue: &Value) {
        let iid = issue["iid"].as_i64().expect("issue sem iid");
        std::fs::write(
            self.dir.join("issue").join(format!("{iid}.json")),
            issue.to_string(),
        )
        .unwrap();
    }

    /// Pai e filhos da issue `iid` na hierarquia de work items.
    pub fn set_hierarchy(
        &self,
        host: &str,
        path: &str,
        iid: i64,
        parent: Option<i64>,
        children: &[i64],
    ) {
        let url = |n: i64| format!("https://{host}/{path}/-/work_items/{n}");
        let widget = json!({
            "type": "HIERARCHY",
            "parent": parent.map(|p| json!({ "iid": p.to_string(), "webUrl": url(p) })),
            "children": {
                "nodes": children
                    .iter()
                    .map(|c| json!({ "iid": c.to_string(), "webUrl": url(*c) }))
                    .collect::<Vec<_>>(),
                "pageInfo": { "hasNextPage": false, "endCursor": null },
            },
        });
        self.set_hierarchy_raw(
            iid,
            json!({ "data": { "project": { "workItems": { "nodes": [{ "widgets": [widget] }] } } } }),
        );
    }

    /// A resposta GraphQL da issue `iid`, como o GitLab a devolveria.
    pub fn set_hierarchy_raw(&self, iid: i64, response: Value) {
        std::fs::write(
            self.dir.join("hierarchy").join(format!("{iid}.json")),
            response.to_string(),
        )
        .unwrap();
    }

    /// Os filhos em várias páginas: a primeira sem cursor e cada seguinte
    /// pedida pelo `endCursor` da anterior.
    pub fn set_hierarchy_pages(&self, iid: i64, pages: &[Value]) {
        let mut cursor: Option<String> = None;
        for page in pages {
            let name = match &cursor {
                None => format!("{iid}.json"),
                Some(c) => format!("{iid}.after-{c}.json"),
            };
            std::fs::write(self.dir.join("hierarchy").join(name), page.to_string()).unwrap();
            cursor = page
                .pointer("/data/project/workItems/nodes/0/widgets/0/children/pageInfo/endCursor")
                .and_then(Value::as_str)
                .map(String::from);
        }
    }

    /// Escopos do token no `personal_access_tokens/self`; `None` = o
    /// endpoint dá 404 (GitLab antigo).
    pub fn set_scopes(&self, scopes: Option<&[&str]>) {
        let _ = std::fs::remove_file(self.dir.join("scopes.json"));
        self.flag("scopes-404", scopes.is_none());
        if let Some(s) = scopes {
            std::fs::write(self.dir.join("scopes.json"), json!(s).to_string()).unwrap();
        }
    }

    /// A leitura da hierarquia da issue `iid` falha (500) enquanto `on`.
    pub fn fail_hierarchy(&self, iid: i64, on: bool) {
        self.flag(&format!("hierarchy/{iid}.fail"), on);
    }

    /// A leitura da issue `iid` (`issues/<iid>`) falha (500) enquanto `on`.
    pub fn fail_issue(&self, iid: i64, on: bool) {
        self.flag(&format!("issue/{iid}.fail"), on);
    }

    fn write_list(&self, dir: &str, id: i64, items: &[Value]) {
        std::fs::write(
            self.dir.join(dir).join(format!("{id}.json")),
            Value::Array(items.to_vec()).to_string(),
        )
        .unwrap();
    }

    /// Os pipelines do MR `iid` (`merge_requests/<iid>/pipelines`).
    pub fn set_pipelines(&self, iid: i64, pipelines: &[Value]) {
        self.write_list("pipelines", iid, pipelines);
    }

    /// Os jobs do pipeline `pipeline` (`pipelines/<id>/jobs`).
    pub fn set_jobs(&self, pipeline: i64, jobs: &[Value]) {
        self.write_list("jobs", pipeline, jobs);
    }

    /// As discussões do MR `iid`.
    pub fn set_discussions(&self, iid: i64, discussions: &[Value]) {
        self.write_list("discussions", iid, discussions);
    }

    /// Os revisores do MR `iid` (`merge_requests/<iid>/reviewers`).
    pub fn set_reviewers(&self, iid: i64, reviewers: &[Value]) {
        self.write_list("reviewers", iid, reviewers);
    }

    /// O usuário `user` é membro do projeto com `access_level`.
    pub fn set_member(&self, user: i64, access_level: i64) {
        std::fs::write(
            self.dir.join("members").join(format!("{user}.json")),
            json!({ "id": user, "access_level": access_level }).to_string(),
        )
        .unwrap();
    }

    /// O log (`trace`) do job `job`.
    pub fn set_trace(&self, job: i64, text: &str) {
        std::fs::write(self.dir.join("trace").join(format!("{job}.txt")), text).unwrap();
    }

    /// A branch publicada no GitLab falso, na ponta `sha`.
    pub fn set_branch(&self, branch: &str, sha: &str) {
        std::fs::write(
            self.dir
                .join("branches")
                .join(format!("{}.json", encode(branch))),
            json!({ "name": branch, "commit": { "id": sha } }).to_string(),
        )
        .unwrap();
    }

    /// A branch passa a ser protegida: o `DELETE` dela dá o 403 do GitLab.
    pub fn protect_branch(&self, branch: &str) {
        std::fs::write(
            self.dir
                .join("branches")
                .join(format!("{}.protected", encode(branch))),
            "",
        )
        .unwrap();
    }

    /// Os caminhos apagados com `DELETE`, na ordem.
    pub fn deletes(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("deletes"))
            .map(|s| s.lines().map(String::from).collect())
            .unwrap_or_default()
    }

    fn flag(&self, name: &str, on: bool) {
        let p = self.dir.join(name);
        if on {
            std::fs::write(p, "").unwrap();
        } else {
            let _ = std::fs::remove_file(p);
        }
    }

    pub fn fail_401(&self, on: bool) {
        self.flag("fail-401", on);
    }

    /// O `mr list` falha ecoando o token na mensagem de erro.
    pub fn echo_token_on_error(&self, on: bool) {
        self.flag("echo-token", on);
    }

    /// Segundos de espera antes de cada resposta; `None` = responde já.
    pub fn set_sleep(&self, secs: Option<u32>) {
        match secs {
            Some(s) => std::fs::write(self.dir.join("sleep"), s.to_string()).unwrap(),
            None => {
                let _ = std::fs::remove_file(self.dir.join("sleep"));
            }
        }
    }

    /// As chamadas registradas, uma por linha.
    pub fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("glab-calls"))
            .map(|s| s.lines().map(String::from).collect())
            .unwrap_or_default()
    }

    pub fn clear_calls(&self) {
        let _ = std::fs::remove_file(self.dir.join("glab-calls"));
    }
}

/// MR da API v4 com os campos que o sync lê. `state` é o do GitLab
/// (`opened`, `merged`, `closed`, `locked`).
pub fn api_mr(host: &str, path: &str, iid: i64, branch: &str, state: &str, sha: &str) -> Value {
    json!({
        "id": 90_000 + iid,
        "iid": iid,
        "project_id": 42,
        "title": format!("MR {iid}"),
        "state": state,
        "source_branch": branch,
        "target_branch": "develop",
        "web_url": format!("https://{host}/{path}/-/merge_requests/{iid}"),
        "updated_at": "2026-10-28T13:15:30.123Z",
        "sha": sha,
    })
}

/// Issue da API v4 com os campos que o sync lê. `state` é o do GitLab
/// (`opened`, `closed`); `labels` são os nomes.
pub fn api_issue(host: &str, path: &str, iid: i64, state: &str, labels: &[&str]) -> Value {
    json!({
        "id": 80_000 + iid,
        "iid": iid,
        "project_id": 42,
        "title": format!("Issue {iid}"),
        "description": null,
        "state": state,
        "labels": labels,
        "milestone": null,
        "assignees": [],
        "web_url": format!("https://{host}/{path}/-/issues/{iid}"),
        "updated_at": "2026-10-28T13:15:30.123Z",
    })
}

/// Job da API (`pipelines/<id>/jobs`). `status` é o do GitLab (`success`,
/// `failed`, `running`, `manual`...).
pub fn api_job(host: &str, path: &str, id: i64, name: &str, status: &str) -> Value {
    json!({
        "id": id,
        "name": name,
        "stage": "test",
        "status": status,
        "allow_failure": false,
        "web_url": format!("https://{host}/{path}/-/jobs/{id}"),
    })
}

/// Discussão resolvível do MR com uma nota de `user` (`user_id`), num
/// arquivo e linha (`at`) ou geral, comentada com o head `sha`.
pub fn api_discussion(
    id: &str,
    note_id: i64,
    user_id: i64,
    user: &str,
    at: Option<(&str, i64)>,
    sha: &str,
    resolved: bool,
) -> Value {
    let position = at.map(|(path, line)| {
        json!({
            "base_sha": "base", "start_sha": "base", "head_sha": sha,
            "position_type": "text",
            "old_path": path, "new_path": path, "old_line": null, "new_line": line,
        })
    });
    json!({
        "id": id,
        "individual_note": false,
        "notes": [{
            "id": note_id,
            "type": if at.is_some() { "DiffNote" } else { "DiscussionNote" },
            "body": format!("comentário {note_id}"),
            "author": { "id": user_id, "username": user },
            "created_at": "2026-11-01T12:00:00.000Z",
            "system": false,
            "resolvable": true,
            "resolved": resolved,
            "position": position,
        }],
    })
}

fn script(dir: &Path) -> String {
    format!(
        r#"#!/bin/sh
d='{dir}'
tok=ausente
if [ -n "${{GITLAB_TOKEN+x}}" ]; then
  if [ "$GITLAB_TOKEN" = "$(cat "$d/token")" ]; then tok=ok; else tok=outra; fi
fi
# Uma escrita só por linha: as chamadas em paralelo não se misturam.
line=glab
tab=$(printf '\t')
for a in "$@"; do line="$line$tab$a"; done
line="$line${{tab}}token=$tok${{tab}}host=${{GITLAB_HOST:-ausente}}"
printf '%s\n' "$line" >> "$d/glab-calls"
if [ -f "$d/sleep" ]; then sleep "$(cat "$d/sleep")"; fi
if [ "$1" = version ]; then
  echo 'glab 1.124.0 (fake)'; exit 0
fi
if [ -f "$d/echo-token" ]; then
  echo "glab: falha com o token $GITLAB_TOKEN" >&2; exit 1
fi
if [ -f "$d/fail-401" ] || [ "$tok" != ok ] || [ "${{GITLAB_HOST:-}}" != "$(cat "$d/host")" ]; then
  echo 'glab: 401 Unauthorized (HTTP 401)' >&2; exit 1
fi
case "$1" in
  mr)
    if [ "$2" = list ]; then
      branch=; prev=
      for a in "$@"; do
        if [ "$prev" = -s ]; then branch="$a"; fi
        prev="$a"
      done
      f="$d/mrs/$branch.json"
      if [ -f "$f" ]; then cat "$f"; else echo '[]'; fi
      exit 0
    fi ;;
  api)
    ep="${{2%%\?*}}"; method=GET; prev=
    for a in "$@"; do
      if [ "$prev" = -X ]; then method="$a"; fi
      prev="$a"
    done
    case "$ep" in
      graphql)
        iid=; after=
        for a in "$@"; do
          case "$a" in
            query=*)
              x="${{a#*workItems(iid: \"}}"; iid="${{x%%\"*}}"
              case "$a" in
                *'after: "'*) x="${{a#*after: \"}}"; after="${{x%%\"*}}" ;;
              esac ;;
          esac
        done
        if [ -f "$d/hierarchy/$iid.fail" ]; then
          echo 'glab: 500 Internal Server Error (HTTP 500)' >&2; exit 1
        fi
        f="$d/hierarchy/$iid.json"
        if [ -n "$after" ]; then f="$d/hierarchy/$iid.after-$after.json"; fi
        if [ -f "$f" ]; then cat "$f"; else echo '{{"data":{{"project":{{"workItems":{{"nodes":[]}}}}}}}}'; fi
        exit 0 ;;
      version)
        echo '{{"version":"17.5.0","revision":"fake"}}'; exit 0 ;;
      projects/*/repository/branches/*)
        f="$d/branches/${{ep##*/}}.json"
        if [ ! -f "$f" ]; then echo 'glab: 404 Branch Not Found (HTTP 404)' >&2; exit 1; fi
        if [ "$method" = DELETE ]; then
          if [ -f "$d/branches/${{ep##*/}}.protected" ]; then
            echo 'glab: 403 Forbidden (HTTP 403)' >&2; exit 1
          fi
          rm -f "$f"; printf '%s\n' "$ep" >> "$d/deletes"; exit 0
        fi
        cat "$f"; exit 0 ;;
      projects/*/merge_requests/*/pipelines|projects/*/merge_requests/*/discussions|projects/*/merge_requests/*/reviewers)
        kind="${{ep##*/}}"; x="${{ep%/*}}"; f="$d/$kind/${{x##*/}}.json"
        if [ -f "$f" ]; then cat "$f"; else echo '[]'; fi
        exit 0 ;;
      projects/*/pipelines/*/jobs)
        x="${{ep%/jobs}}"; f="$d/jobs/${{x##*/}}.json"
        if [ -f "$f" ]; then cat "$f"; else echo '[]'; fi
        exit 0 ;;
      projects/*/members/all/*)
        f="$d/members/${{ep##*/}}.json"
        if [ -f "$f" ]; then cat "$f"; exit 0; fi
        echo 'glab: 404 Not found (HTTP 404)' >&2; exit 1 ;;
      projects/*/jobs/*/trace)
        x="${{ep%/trace}}"; f="$d/trace/${{x##*/}}.txt"
        if [ -f "$f" ]; then cat "$f"; exit 0; fi
        echo 'glab: 404 Not found (HTTP 404)' >&2; exit 1 ;;
      projects/*/issues)
        q="&${{2#*\?}}"; p="${{q#*&page=}}"; p="${{p%%&*}}"
        f="$d/issues/$p.json"
        if [ -f "$f" ]; then cat "$f"; else echo '[]'; fi
        exit 0 ;;
      personal_access_tokens/self)
        if [ -f "$d/scopes-404" ]; then echo 'glab: 404 Not found (HTTP 404)' >&2; exit 1; fi
        s='["api"]'
        if [ -f "$d/scopes.json" ]; then s="$(cat "$d/scopes.json")"; fi
        echo "{{\"id\":1,\"name\":\"ctower\",\"active\":true,\"scopes\":$s}}"; exit 0 ;;
      projects/*/issues/*)
        if [ -f "$d/issue/${{ep##*/}}.fail" ]; then
          echo 'glab: 500 Internal Server Error (HTTP 500)' >&2; exit 1
        fi
        f="$d/issue/${{ep##*/}}.json"
        if [ -f "$f" ]; then cat "$f"; exit 0; fi
        echo 'glab: 404 Not found (HTTP 404)' >&2; exit 1 ;;
      projects/*/merge_requests/*)
        f="$d/mr/${{ep##*/}}.json"
        if [ -f "$f" ]; then cat "$f"; exit 0; fi
        echo 'glab: 404 Not found (HTTP 404)' >&2; exit 1 ;;
    esac ;;
esac
echo "comando não suportado pelo glab falso: $*" >&2
exit 2
"#,
        dir = dir.display()
    )
}

/// Grava o script executável por um `sh` filho, e não por este processo: um
/// `fork` concorrente de outro teste herdaria o descritor de escrita até o
/// seu `exec`, e executar o script nesse intervalo dá ETXTBSY ("Text file
/// busy") no Linux.
fn write_exec(path: &Path, body: &str) {
    let ok = std::process::Command::new("sh")
        .args([
            "-c",
            "printf '%s' \"$2\" > \"$1\" && chmod 755 \"$1\"",
            "sh",
        ])
        .arg(path)
        .arg(body)
        .status()
        .unwrap()
        .success();
    assert!(ok, "gravar {}", path.display());
}
