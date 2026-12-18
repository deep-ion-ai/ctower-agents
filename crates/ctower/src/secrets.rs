//! `ctower secrets ...` no ambiente (issue #184): a chave do ambiente que
//! recebe os secrets do hub (`<config>/env.key`) e o cache cifrado deles
//! (`<data>/secrets-cache.age`).
//!
//! `ctower secret get NOME` (#165), dentro de uma sessão: o valor atual de
//! um secret ou variável para o projeto da sessão, pedido ao ctowerd com o
//! token da sessão (`CTOWER_SESSION_TOKEN`).
//!
//! `ctower secret list [--json]` (#454), dentro de uma sessão: os metadados
//! das entradas que valem para a sessão (nome, tipo, escopo, data), nunca os
//! valores.

use ct_sessions::Dirs;
use serde_json::Value;
use std::time::Duration;

const ROTATE_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// Prazo de `ctower secret get` (o daemon decifra o cache local).
const GET_TIMEOUT: Duration = Duration::from_secs(10);

/// Código de saída de `secret get` para nome que não vale na sessão
/// (inexistente, de outro projeto, reservado ou inválido).
pub const NOT_FOUND_EXIT: i32 = 2;

/// `ctower secret get NOME`: imprime o valor atual no stdout, sem quebra de
/// linha. Erro no stderr, nunca com o valor: [`NOT_FOUND_EXIT`] para o nome,
/// `1` para o resto (fora de uma sessão, token recusado, daemon fora do ar,
/// cache ausente ou ilegível).
pub fn get(name: &str) -> i32 {
    match fetch(name) {
        Ok(value) => {
            use std::io::Write;
            let mut out = std::io::stdout().lock();
            if out
                .write_all(value.as_bytes())
                .and_then(|()| out.flush())
                .is_err()
            {
                return 1;
            }
            0
        }
        Err((code, e)) => {
            eprintln!("ctower secret get {name}: {e}");
            code
        }
    }
}

/// `ctower secret list [--json]`: uma linha por entrada (nome, tipo, escopo e
/// data da última mudança) ou, com `json`, a lista em JSON. Nunca valores.
/// Sem entrega do hub ainda: lista vazia, com aviso no stderr. Erros no
/// stderr com saída `1` (fora de uma sessão, token recusado, daemon fora do
/// ar, cache ilegível).
pub fn list(json: bool) -> i32 {
    let body = match session_post("/session/secrets", &serde_json::json!({}), GET_TIMEOUT) {
        Ok(b) => b,
        Err((_, e)) => {
            eprintln!("ctower secret list: {e}");
            return 1;
        }
    };
    let v: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("ctower secret list: resposta inválida do ctowerd: {e}");
            return 1;
        }
    };
    if v["delivered"] == false {
        eprintln!(
            "ctower secret list: o ambiente ainda não recebeu entrega do hub; nenhuma entrada"
        );
    }
    let entries = v["entries"].as_array().cloned().unwrap_or_default();
    if json {
        println!("{}", Value::Array(entries));
        return 0;
    }
    for line in list_lines(&entries) {
        println!("{line}");
    }
    0
}

/// Linhas da lista, com as colunas alinhadas.
fn list_lines(entries: &[Value]) -> Vec<String> {
    let rows: Vec<[String; 4]> = entries
        .iter()
        .map(|e| {
            let kind = match e["kind"].as_str() {
                Some("secret") => "secret",
                Some("variable") => "variável",
                _ => "?",
            };
            let scope = match e["scope"].as_str() {
                Some("project") => "projeto",
                Some("global") => "global",
                _ => "?",
            };
            let date = e["updated_at"].as_i64().map_or("-".to_string(), date_of);
            [
                e["name"].as_str().unwrap_or("?").to_string(),
                kind.to_string(),
                scope.to_string(),
                date,
            ]
        })
        .collect();
    let width = |i: usize| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let (w0, w1, w2) = (width(0), width(1), width(2));
    let pad = |s: &str, w: usize| format!("{s}{}", " ".repeat(w - s.chars().count()));
    rows.iter()
        .map(|r| {
            format!(
                "{}  {}  {}  {}",
                pad(&r[0], w0),
                pad(&r[1], w1),
                pad(&r[2], w2),
                r[3]
            )
        })
        .collect()
}

/// `AAAA-MM-DD` em UTC de um instante em ms.
fn date_of(ms: i64) -> String {
    let (y, m, d) = ct_core::civil_from_days(ms.div_euclid(86_400_000));
    format!("{y:04}-{m:02}-{d:02}")
}

fn fetch(name: &str) -> Result<String, (i32, String)> {
    session_post(
        "/session/secret",
        &serde_json::json!({ "name": name }),
        GET_TIMEOUT,
    )
}

/// `POST <CTOWER_URL><path>` com o token da sessão (`CTOWER_SESSION_TOKEN`):
/// o corpo da resposta, ou `(código de saída, mensagem)`; 400 e 404 dão
/// [`NOT_FOUND_EXIT`] (o `secret list` sai com `1` em qualquer erro).
fn session_post(path: &str, body: &Value, timeout: Duration) -> Result<String, (i32, String)> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let token = env(ct_sessions::SESSION_TOKEN_ENV).ok_or_else(|| {
        (
            1,
            format!(
                "{} ausente: rode dentro de uma sessão do Control Tower",
                ct_sessions::SESSION_TOKEN_ENV
            ),
        )
    })?;
    let url = env("CTOWER_URL").ok_or_else(|| (1, "CTOWER_URL ausente".to_string()))?;
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(2))
        .timeout(timeout)
        .build();
    let resp = agent
        .post(&format!("{}{path}", url.trim_end_matches('/')))
        .set("Authorization", &format!("Bearer {token}"))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string());
    match resp {
        Ok(r) => r.into_string().map_err(|e| (1, e.to_string())),
        Err(ureq::Error::Status(code, r)) => {
            let msg = r.into_string().unwrap_or_default().trim().to_string();
            let exit = if matches!(code, 400 | 404) {
                NOT_FOUND_EXIT
            } else {
                1
            };
            Err((
                exit,
                if msg.is_empty() {
                    format!("HTTP {code}")
                } else {
                    msg
                },
            ))
        }
        Err(ureq::Error::Transport(e)) => Err((1, format!("ctowerd fora do ar: {e}"))),
    }
}

/// Prazo de `ctower git-credential get`: o daemon pode rodar o comando de
/// credencial da conexão (`CREDENTIAL_DEADLINE`, 10 s) antes de responder.
const GIT_CREDENTIAL_TIMEOUT: Duration = Duration::from_secs(30);

/// `ctower git-credential <get|store|erase>` (#334): o credential helper do
/// git das sessões do GitLab. `get` lê do stdin os campos que o git manda
/// (`protocol`, `host`, ...) e imprime `username=` e `password=` com o token
/// da conexão do GitLab do projeto, pedido ao ctowerd com o token da sessão.
/// Host que não é o da conexão: nada no stdout e saída `0`, para o git seguir
/// com os outros helpers. Fora de uma sessão (variáveis ausentes), com a
/// sessão encerrada (401) ou com o daemon fora do ar: o motivo no stderr e
/// saída `1` (o git avisa e segue para o próximo helper). `store` e `erase` não fazem
/// nada: a credencial é da conexão, não do git. Falha ao resolver o token:
/// motivo no stderr (nunca o valor) e saída `1`.
pub fn git_credential(op: &str) -> i32 {
    if op != "get" {
        return 0;
    }
    let mut input = String::new();
    if std::io::Read::read_to_string(&mut std::io::stdin(), &mut input).is_err() {
        return 0;
    }
    let field = |k: &str| {
        input
            .lines()
            .find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
            .unwrap_or("")
            .to_string()
    };
    let body = serde_json::json!({ "protocol": field("protocol"), "host": field("host") });
    match session_post("/session/git-credential", &body, GIT_CREDENTIAL_TIMEOUT) {
        Ok(out) => {
            use std::io::Write;
            let mut stdout = std::io::stdout().lock();
            if stdout
                .write_all(out.as_bytes())
                .and_then(|()| stdout.flush())
                .is_err()
            {
                return 1;
            }
            0
        }
        Err((NOT_FOUND_EXIT, _)) => 0,
        Err((code, e)) => {
            eprintln!("ctower git-credential: {e}");
            code
        }
    }
}

/// Pede ao ctowerd que troque a chave do ambiente e puxe a configuração (o
/// hub reentrega os secrets para a chave nova). Com o daemon fora do ar,
/// troca aqui mesmo: o cache é recifrado e a chave nova vai ao hub no
/// próximo pull do daemon.
pub fn rotate_env_key() -> i32 {
    match rotate() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("erro: {e}");
            1
        }
    }
}

fn rotate() -> Result<(), String> {
    let (url, token) = crate::status::daemon()?;
    let agent = ureq::AgentBuilder::new().timeout(ROTATE_TIMEOUT).build();
    let resp = agent
        .post(&format!("{url}/secrets/rotate-env-key"))
        .set("Authorization", &format!("Bearer {token}"))
        .call();
    let body = match resp {
        Ok(r) => r.into_string().map_err(|e| e.to_string())?,
        Err(ureq::Error::Status(_, r)) => {
            return Err(r.into_string().unwrap_or_default().trim().to_string())
        }
        Err(ureq::Error::Transport(_)) => return rotate_offline(),
    };
    let r: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    println!(
        "chave do ambiente trocada: {}",
        r["public_key"].as_str().unwrap_or("?")
    );
    if r["cache_kept"] == true {
        println!("cache de secrets recifrado para a chave nova");
    }
    match &r["pull"] {
        Value::Null => println!("ambiente não ligado a um hub: nada a reentregar"),
        c => {
            crate::hub::summarize_config(c);
            if c["ok"] != true {
                println!("o hub recebe a chave nova no próximo pull do ctowerd");
            }
        }
    }
    Ok(())
}

fn rotate_offline() -> Result<(), String> {
    let d = Dirs::from_env().map_err(|e| e.to_string())?;
    let cache = ct_secrets::EnvCache::new(d.env_key_file(), d.secrets_cache_file());
    let r = cache.rotate_key().map_err(|e| e.to_string())?;
    println!(
        "ctowerd fora do ar: chave do ambiente trocada aqui: {}",
        r.public
    );
    if r.cache_kept {
        println!("cache de secrets recifrado para a chave nova");
    }
    println!("o hub recebe a chave nova no próximo pull do ctowerd");
    Ok(())
}
