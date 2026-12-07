//! GitHub falso para testes: servidor HTTP/1.1 mínimo em `127.0.0.1`, com
//! ETag, paginação e falhas programadas; e um `gh` falso que imprime o token.

use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Falha programada: status, cabeçalhos e corpo (`None` = o padrão,
/// `{"message": "falha programada"}`).
type Failure = (u16, Vec<(String, String)>, Option<Value>);

struct Route {
    body: Value,
    etag: String,
    link: Option<String>,
}

#[derive(Default)]
struct State {
    token: String,
    routes: HashMap<String, Route>,
    fails: HashMap<String, VecDeque<Failure>>,
    delay: Duration,
    requests: Vec<(String, Option<String>)>,
    /// (método, caminho) de cada requisição.
    calls: Vec<(String, String)>,
    /// (caminho, corpo JSON) de cada `POST`, `PUT` e `PATCH`.
    posted: Vec<(String, Value)>,
    /// `GET` que responde `302` para outro caminho deste servidor.
    redirects: HashMap<String, String>,
    /// Repositórios renomeados (`owner/repo` antigo → novo).
    renamed: HashMap<String, String>,
    /// Texto servido sem exigir token (o endereço temporário do log).
    raw: HashMap<String, String>,
    /// Respostas do `POST /graphql`: (variáveis esperadas, resposta).
    graphql: Vec<(Value, Value)>,
    /// `X-OAuth-Scopes` das leituras, se o token é clássico.
    scopes: Option<String>,
}

/// Servidor GitHub falso. As rotas são casadas pelo caminho completo com a
/// query, exatamente como o cliente envia. `DELETE` de uma rota publicada a
/// remove (`204`); o de `.../git/refs/heads/<b>` remove também a leitura
/// `.../git/ref/heads/<b>`, como no GitHub. `DELETE` do que não existe dá o
/// `422` "Reference does not exist". `POST` numa rota publicada responde
/// `201` com o corpo dela e guarda o enviado ([`FakeGitHub::posted`]);
/// `PUT` e `PATCH`, o mesmo com `200`. `POST /graphql` responde `200` com a
/// resposta publicada por [`FakeGitHub::set_graphql`] para as variáveis
/// enviadas.
#[derive(Clone)]
pub struct FakeGitHub {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
}

impl FakeGitHub {
    /// Sobe o servidor; só aceita `Authorization: Bearer <token>`.
    pub fn start(token: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            token: token.to_string(),
            ..State::default()
        }));
        let st = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let st = Arc::clone(&st);
                std::thread::spawn(move || {
                    let _ = handle(stream, &st);
                });
            }
        });
        FakeGitHub { addr, state }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Publica `body` em `path`. O ETag muda quando o corpo muda.
    pub fn set(&self, path: &str, body: Value) {
        let mut st = self.state.lock().unwrap();
        let link = st.routes.remove(path).and_then(|r| r.link);
        st.routes.insert(
            path.to_string(),
            Route {
                etag: etag_of(&body),
                body,
                link,
            },
        );
    }

    /// Publica uma listagem em várias páginas: a primeira em `path`, as
    /// seguintes em `path&page=N`, ligadas por `Link: rel="next"`.
    pub fn set_pages(&self, path: &str, pages: Vec<Value>) {
        let sep = if path.contains('?') { '&' } else { '?' };
        let key = |i: usize| match i {
            0 => path.to_string(),
            i => format!("{path}{sep}page={}", i + 1),
        };
        let n = pages.len();
        for (i, body) in pages.into_iter().enumerate() {
            self.set(&key(i), body);
            let link = (i + 1 < n).then(|| format!("{}{}", self.url(), key(i + 1)));
            self.state
                .lock()
                .unwrap()
                .routes
                .get_mut(&key(i))
                .unwrap()
                .link = link;
        }
    }

    /// Força o `Link: rel="next"` de uma rota (ex.: para outro host).
    pub fn set_link(&self, path: &str, next: &str) {
        self.state
            .lock()
            .unwrap()
            .routes
            .get_mut(path)
            .expect("rota publicada")
            .link = Some(next.to_string());
    }

    /// `GET path` (com token) responde `302` para `to`, outro caminho deste
    /// servidor (o log do job do Actions, #129).
    pub fn set_redirect(&self, path: &str, to: &str) {
        self.state
            .lock()
            .unwrap()
            .redirects
            .insert(path.to_string(), to.to_string());
    }

    /// O repositório `from` (`owner/repo`) passou a ser `to`: como no GitHub,
    /// o caminho antigo responde `301` na leitura e `307` na escrita (#423).
    pub fn rename_repo(&self, from: &str, to: &str) {
        self.state
            .lock()
            .unwrap()
            .renamed
            .insert(from.to_string(), to.to_string());
    }

    /// Publica `text` em `path` como texto, sem exigir token (como o
    /// endereço temporário para onde o GitHub redireciona o log).
    pub fn set_text(&self, path: &str, text: &str) {
        self.state
            .lock()
            .unwrap()
            .raw
            .insert(path.to_string(), text.to_string());
    }

    /// A próxima requisição a `path` recebe `status` com estes cabeçalhos.
    pub fn fail_next(&self, path: &str, status: u16, headers: &[(&str, &str)]) {
        let h = headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.state
            .lock()
            .unwrap()
            .fails
            .entry(path.to_string())
            .or_default()
            .push_back((status, h, None));
    }

    /// A próxima requisição a `path` recebe `status` com este corpo JSON
    /// (ex.: o `422` de validação do GitHub, com `errors`).
    pub fn fail_next_with(&self, path: &str, status: u16, body: Value) {
        self.state
            .lock()
            .unwrap()
            .fails
            .entry(path.to_string())
            .or_default()
            .push_back((status, vec![], Some(body)));
    }

    /// Publica a resposta GraphQL (`{"data": ...}` inteiro) das consultas
    /// cujas `variables` têm todos os campos de `variables` (a última
    /// publicada vence). Sem resposta publicada, o `POST /graphql` responde
    /// `200` com o erro `NOT_FOUND`, como o GitHub.
    pub fn set_graphql(&self, variables: Value, response: Value) {
        let mut st = self.state.lock().unwrap();
        st.graphql.retain(|(v, _)| v != &variables);
        st.graphql.push((variables, response));
    }

    /// Consultas GraphQL recebidas: as `variables` de cada uma.
    pub fn graphql_calls(&self) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .posted
            .iter()
            .filter(|(p, _)| p == "/graphql")
            .map(|(_, b)| b.get("variables").cloned().unwrap_or(Value::Null))
            .collect()
    }

    /// Escopos que as leituras informam (`X-OAuth-Scopes`).
    pub fn set_scopes(&self, scopes: &str) {
        self.state.lock().unwrap().scopes = Some(scopes.to_string());
    }

    /// Atraso antes de cada resposta.
    pub fn set_delay(&self, d: Duration) {
        self.state.lock().unwrap().delay = d;
    }

    /// Requisições recebidas: (caminho com query, `If-None-Match`).
    pub fn requests(&self) -> Vec<(String, Option<String>)> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn clear_requests(&self) {
        let mut st = self.state.lock().unwrap();
        st.requests.clear();
        st.calls.clear();
    }

    /// Requisições recebidas: (método, caminho com query).
    pub fn calls(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().calls.clone()
    }

    /// Corpos dos `POST`, `PUT` e `PATCH` recebidos: (caminho, JSON).
    pub fn posted(&self) -> Vec<(String, Value)> {
        self.state.lock().unwrap().posted.clone()
    }
}

fn out_addr(stream: &TcpStream) -> String {
    stream
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_default()
}

/// O caminho novo de `path`, se ele é de um repositório renomeado.
fn renamed_path(renamed: &HashMap<String, String>, path: &str) -> Option<String> {
    renamed.iter().find_map(|(from, to)| {
        let rest = path.strip_prefix(&format!("/repos/{from}"))?;
        (rest.is_empty() || rest.starts_with(['/', '?'])).then(|| format!("/repos/{to}{rest}"))
    })
}

fn etag_of(v: &Value) -> String {
    let mut h = DefaultHasher::new();
    v.to_string().hash(&mut h);
    format!("\"{:016x}\"", h.finish())
}

fn handle(stream: TcpStream, st: &Mutex<State>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let method = line.split_whitespace().next().unwrap_or("GET").to_string();
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let if_none_match = headers.get("if-none-match").cloned();
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut sent = vec![0u8; len];
    std::io::Read::read_exact(&mut reader, &mut sent)?;
    let delay = {
        let mut s = st.lock().unwrap();
        s.requests.push((path.clone(), if_none_match.clone()));
        s.calls.push((method.clone(), path.clone()));
        s.delay
    };
    if !delay.is_zero() {
        std::thread::sleep(delay);
    }

    let (status, extra, body) = {
        let mut s = st.lock().unwrap();
        let auth_ok = headers.get("authorization") == Some(&format!("Bearer {}", s.token));
        if let Some((code, h, body)) = s.fails.get_mut(&path).and_then(VecDeque::pop_front) {
            let body = body.unwrap_or_else(|| json!({ "message": "falha programada" }));
            (code, h, body.to_string())
        } else if let Some(text) = s.raw.get(&path) {
            // Endereço temporário: o cliente não manda o token aqui.
            if headers.contains_key("authorization") {
                (400, vec![], "token no redirecionamento".to_string())
            } else {
                (200, vec![], text.clone())
            }
        } else if !auth_ok {
            (
                401,
                vec![],
                json!({ "message": "Bad credentials" }).to_string(),
            )
        } else if let Some(to) = s.redirects.get(&path) {
            let loc = format!("http://{}{to}", out_addr(&stream));
            (302, vec![("Location".to_string(), loc)], String::new())
        } else if let Some(to) = renamed_path(&s.renamed, &path) {
            let loc = format!("http://{}{to}", out_addr(&stream));
            let code = if method == "GET" { 301 } else { 307 };
            let body = json!({ "message": "Moved Permanently", "url": loc }).to_string();
            (code, vec![("Location".to_string(), loc)], body)
        } else if method == "DELETE" {
            let read = path.replace("/git/refs/", "/git/ref/");
            let a = s.routes.remove(&path).is_some();
            let b = s.routes.remove(&read).is_some();
            if a || b {
                (204, vec![], String::new())
            } else {
                (
                    422,
                    vec![],
                    json!({ "message": "Reference does not exist" }).to_string(),
                )
            }
        } else if method == "POST" && path == "/graphql" {
            let sent: Value = serde_json::from_slice(&sent).unwrap_or(Value::Null);
            let vars = sent.get("variables").cloned().unwrap_or(Value::Null);
            s.posted.push((path.clone(), sent));
            let found = s.graphql.iter().rev().find(|(want, _)| {
                want.as_object()
                    .is_some_and(|w| w.iter().all(|(k, v)| vars.get(k) == Some(v)))
            });
            let body = match found {
                Some((_, r)) => r.clone(),
                None => json!({
                    "data": null,
                    "errors": [{ "type": "NOT_FOUND", "message": "Could not resolve to a node" }],
                }),
            };
            (200, vec![], body.to_string())
        } else if matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
            let sent = serde_json::from_slice(&sent).unwrap_or(Value::Null);
            s.posted.push((path.clone(), sent));
            let code = if method == "POST" { 201 } else { 200 };
            match s.routes.get(&path) {
                Some(r) => (code, vec![], r.body.to_string()),
                None => (404, vec![], json!({ "message": "Not Found" }).to_string()),
            }
        } else if let Some(r) = s.routes.get(&path) {
            let mut h = vec![("ETag".to_string(), r.etag.clone())];
            if let Some(l) = &r.link {
                h.push(("Link".into(), format!("<{l}>; rel=\"next\"")));
            }
            if let Some(x) = &s.scopes {
                h.push(("X-OAuth-Scopes".into(), x.clone()));
            }
            if if_none_match.as_deref() == Some(r.etag.as_str()) {
                (304, h, String::new())
            } else {
                (200, h, r.body.to_string())
            }
        } else {
            (404, vec![], json!({ "message": "Not Found" }).to_string())
        }
    };

    let mut out = stream;
    let mut resp = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    resp.push_str(&body);
    out.write_all(resp.as_bytes())?;
    out.flush()
}

/// Prazo do `gh auth token` para clientes com o [`fake_gh`] (ou outro `gh`
/// falso gravado pelo teste): no macOS, a primeira execução de um executável
/// recém-gravado passa pela avaliação do sistema (~300 ms, em fila única para
/// a máquina toda); com muitos testes criando executáveis em paralelo, a fila
/// passa dos 5 s do [`crate::DEFAULT_TOKEN_TIMEOUT`] de produção.
pub const FAKE_GH_TOKEN_TIMEOUT: Duration = Duration::from_secs(60);

/// `gh` falso em `dir`: imprime `token` e conta as chamadas em `dir/gh-calls`.
/// O cliente que o usa leva [`FAKE_GH_TOKEN_TIMEOUT`] no `GhConfig`.
pub fn fake_gh(dir: &Path, token: &str) -> PathBuf {
    let bin = dir.join("gh");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\necho x >> '{}'\nprintf '%s\\n' '{token}'\n",
            dir.join("gh-calls").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// Quantas vezes o `gh` falso de `dir` foi chamado.
pub fn fake_gh_calls(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("gh-calls"))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}
