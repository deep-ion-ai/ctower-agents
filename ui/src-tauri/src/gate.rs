//! Allowlist dos métodos que a WebView chama pela ponte (#231).
//!
//! `daemon_call` e `hub_call` são o "call genérico": aceitam um nome de
//! método vindo do JavaScript. Por isso só passam o que está aqui:
//!
//! - ambiente: os métodos do registro (`ct_http::methods`) com o escopo
//!   [`Scope::Ui`], menos os [`SENSITIVE_ENV`], que só chegam pelo comando
//!   dedicado da tabela;
//! - hub: [`HUB_METHODS`], lista de hoje (o hub ainda não tem registro
//!   tipado; ver o corpo do PR de #231).
//!
//! Fora da lista a ponte devolve [`METHOD_NOT_FOUND`], o mesmo código que o
//! daemon dá para método desconhecido, e o método nem chega ao cliente.

use crate::bridge::{Bridge, BridgeError};
use ct_http::methods::{allowed_in, Scope};
use serde_json::Value;

/// `-32601`: método fora do que a ponte aceita (como o daemon, para desconhecido).
pub const METHOD_NOT_FOUND: i64 = -32601;

/// Métodos do ambiente que nunca passam pelo `daemon_call`: segredo, shell,
/// configuração, instalação, limpeza, aprovação de permissão ou escrita no
/// GitHub. Cada um tem um comando Tauri dedicado (nome à direita), que chama
/// o método com o nome fixo. Testes em `tests` conferem a tabela com o
/// registro e com `lib.rs`.
pub const SENSITIVE_ENV: &[(&str, &str)] = &[
    ("github.pr.comment", "github_pr_comment"),
    ("env.update", "env_update"),
    ("env.rollback", "env_rollback"),
    ("env.config.set", "env_config_set"),
    ("env.connections.set", "env_connections_set"),
    ("shell.open", "shell_open"),
    ("shell.close", "shell_close"),
    ("session.input", "session_input"),
    ("session.permission.respond", "session_permission_respond"),
    ("cleanup.run", "cleanup_run"),
];

/// Métodos do hub que a UI desktop chama, achados nas chamadas `hubCall` de
/// `ui/src` e conferidos contra os despachos do `cthubd`. Excluídos de
/// propósito: `hub.env.call` (leva qualquer método de ambiente sem passar
/// por esta allowlist) e os nomes de evento (`*.changed`, `hub.logs.lines`).
/// Sem sensíveis separados ainda: ver o corpo do PR.
pub const HUB_METHODS: &[&str] = &[
    "hub.assignments.add",
    "hub.assignments.list",
    "hub.assignments.remove",
    "hub.autopilot.deps.set",
    "hub.autopilot.digest",
    "hub.autopilot.pause",
    "hub.autopilot.policy.get",
    "hub.autopilot.policy.preview",
    "hub.autopilot.policy.set",
    "hub.autopilot.resume",
    "hub.autopilot.set",
    "hub.autopilot.status",
    "hub.autopilot.wip",
    "hub.backup.get",
    "hub.backup.run",
    "hub.backup.set",
    "hub.backup.test",
    "hub.connections.add",
    "hub.connections.delete",
    "hub.connections.list",
    "hub.connections.test",
    "hub.connections.update",
    "hub.control_room.projects",
    "hub.dashboard.get",
    "hub.envs.list",
    "hub.envs.set_autonomous",
    "hub.epic_run.approve",
    "hub.epic_run.cancel",
    "hub.epic_run.decide",
    "hub.epic_run.events",
    "hub.epic_run.handback",
    "hub.epic_run.interrupt",
    "hub.epic_run.list",
    "hub.epic_run.pause",
    "hub.epic_run.replan",
    "hub.epic_run.resume",
    "hub.epic_run.set_code_review",
    "hub.epic_run.set_node",
    "hub.epic_run.set_parallel",
    "hub.epic_run.start",
    "hub.epic_run.status",
    "hub.health.get",
    "hub.ideas.decide",
    "hub.ideas.get",
    "hub.ideas.list",
    "hub.info",
    "hub.logs.follow",
    "hub.logs.tail",
    "hub.logs.unfollow",
    "hub.plan.accounts",
    "hub.projects.add",
    "hub.projects.delete",
    "hub.projects.impact",
    "hub.projects.list",
    "hub.projects.move",
    "hub.projects.release",
    "hub.projects.rename",
    "hub.projects.sync",
    "hub.projects.update",
    "hub.proposals.decide",
    "hub.proposals.list",
    "hub.prs.sensitive",
    "hub.push.list",
    "hub.push.remove",
    "hub.push.subscribe",
    "hub.push.test",
    "hub.push.update",
    "hub.push.vapid_key",
    "hub.quarantine.discard",
    "hub.ranking.get",
    "hub.recovery.generate",
    "hub.recovery.status",
    "hub.recovery.verify",
    "hub.release.status",
    "hub.resources.get",
    "hub.rules.get",
    "hub.rules.history",
    "hub.rules.import",
    "hub.rules.proposals.decide",
    "hub.rules.proposals.list",
    "hub.rules.set",
    "hub.secrets.delete",
    "hub.secrets.list",
    "hub.secrets.rotate_pending_dismiss",
    "hub.secrets.set",
    "hub.status",
    "hub.sync.now",
    "hub.tracker.add_issue",
    "hub.tree.get",
    "hub.update.check",
    "hub.update.get",
    "hub.update.rollback",
    "hub.update.start",
    "hub.update.status",
    "hub.web.sessions.list",
    "hub.web.sessions.revoke",
    "hub.workitem.body",
    "hub.workitem.check_log",
    "hub.workitem.history",
    "hub.workitem.move",
    "hub.workitem.pr_feedback",
    "hub.workitem.set_model",
    "hub.workitem.set_priority",
    "hub.workitem.set_status",
];

fn refused(message: String) -> BridgeError {
    BridgeError {
        code: METHOD_NOT_FOUND,
        message,
        data: None,
    }
}

/// Comando dedicado de um método sensível do ambiente, se ele for um.
pub fn sensitive_command(method: &str) -> Option<&'static str> {
    SENSITIVE_ENV
        .iter()
        .find(|(m, _)| *m == method)
        .map(|(_, cmd)| *cmd)
}

/// `Ok` se o `daemon_call` pode levar `method` ao ambiente.
pub fn check_env(method: &str) -> Result<(), BridgeError> {
    if let Some(cmd) = sensitive_command(method) {
        return Err(refused(format!(
            "método sensível: use o comando dedicado `{cmd}`"
        )));
    }
    if !allowed_in(method, Scope::Ui) {
        return Err(refused(format!("método fora da allowlist da UI: {method}")));
    }
    Ok(())
}

/// `Ok` se o `hub_call` pode levar `method` ao hub.
pub fn check_hub(method: &str) -> Result<(), BridgeError> {
    if HUB_METHODS.contains(&method) {
        Ok(())
    } else {
        Err(refused(format!(
            "método fora da allowlist do hub: {method}"
        )))
    }
}

/// O `daemon_call`: confere a allowlist e só então chama o ambiente.
pub async fn env_generic(
    bridge: &Bridge,
    env: &str,
    method: &str,
    params: Value,
) -> Result<Value, BridgeError> {
    check_env(method)?;
    bridge.call(env, method, params).await
}

/// O `hub_call`: confere a allowlist e só então chama o hub.
pub async fn hub_generic(
    bridge: &Bridge,
    hub_id: &str,
    method: &str,
    params: Value,
) -> Result<Value, BridgeError> {
    check_hub(method)?;
    bridge.call(hub_id, method, params).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::tests::Collect;
    use crate::bridge::Resolver;
    use crate::envs::UiConfig;
    use serde_json::json;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    const LIB_RS: &str = include_str!("lib.rs");

    fn bridge() -> Arc<Bridge> {
        let resolve: Resolver = Arc::new(|_| Err("sem token".into()));
        Bridge::new(
            Arc::new(Collect::default()),
            resolve,
            UiConfig::default().notify,
        )
    }

    /// Ambiente que não existe: se a chamada chegar à ponte, a resposta é
    /// `INVALID_PARAMS` ("ambiente desconhecido"). Recusa = `METHOD_NOT_FOUND`.
    const NO_ENV: &str = "nao-existe";

    #[tokio::test]
    async fn metodo_fora_da_allowlist_e_recusado_na_ponte() {
        let b = bridge();
        for m in ["metodo.inexistente", "hub.env.call", "hub.secrets.list"] {
            let e = env_generic(&b, NO_ENV, m, json!({})).await.unwrap_err();
            assert_eq!(e.code, METHOD_NOT_FOUND, "{m}: {e:?}");
        }
    }

    #[tokio::test]
    async fn metodo_permitido_chega_ao_ambiente() {
        let b = bridge();
        let e = env_generic(&b, NO_ENV, "env.info", json!({}))
            .await
            .unwrap_err();
        assert_eq!(e.code, crate::bridge::BRIDGE_INVALID_PARAMS, "{e:?}");
    }

    #[tokio::test]
    async fn metodos_sensiveis_nao_passam_pelo_generico() {
        let b = bridge();
        for (m, cmd) in SENSITIVE_ENV {
            let e = env_generic(&b, NO_ENV, m, json!({})).await.unwrap_err();
            assert_eq!(e.code, METHOD_NOT_FOUND, "{m} passou pelo genérico");
            assert!(e.message.contains(cmd), "{m}: {}", e.message);
        }
    }

    #[tokio::test]
    async fn hub_fora_da_lista_e_recusado_e_a_da_lista_passa() {
        let b = bridge();
        let e = hub_generic(&b, "hub", "hub.env.call", json!({}))
            .await
            .unwrap_err();
        assert_eq!(e.code, METHOD_NOT_FOUND);
        let e = hub_generic(&b, "hub", "hub.secrets.list", json!({}))
            .await
            .unwrap_err();
        assert_eq!(e.code, crate::bridge::BRIDGE_INVALID_PARAMS, "{e:?}");
    }

    #[test]
    fn sensiveis_sao_do_registro_e_tem_comando_registrado() {
        let mut seen = BTreeSet::new();
        for (m, cmd) in SENSITIVE_ENV {
            assert!(seen.insert(*m), "repetido: {m}");
            assert!(
                ct_http::methods::find(m).is_some_and(|s| s.scopes.contains(&Scope::Ui)),
                "{m} não é método de UI do registro"
            );
            assert!(
                LIB_RS.contains(&format!("fn {cmd}(")),
                "{cmd} não é comando em lib.rs"
            );
            assert!(
                LIB_RS.contains(&format!("            {cmd},\n")),
                "{cmd} não está em generate_handler!"
            );
        }
    }

    #[test]
    fn escopo_de_ui_vale_no_generico_exceto_sensiveis() {
        assert!(check_env("projects.list").is_ok());
        assert!(check_env("env.info").is_ok());
        assert!(check_env("sync.now").is_ok());
        assert!(check_env("shell.list").is_ok());
        assert_eq!(check_env("env.update").unwrap_err().code, METHOD_NOT_FOUND);
    }

    #[test]
    fn lista_do_hub_sem_repetidos_bypass_nem_eventos() {
        let mut seen = BTreeSet::new();
        for m in HUB_METHODS {
            assert!(seen.insert(*m), "repetido: {m}");
            assert!(m.starts_with("hub."), "{m}");
            assert!(!m.ends_with(".changed"), "evento na lista: {m}");
        }
        assert!(!HUB_METHODS.contains(&"hub.env.call"));
        assert!(!HUB_METHODS.contains(&"hub.logs.lines"));
    }

    /// Registro gerado do hub (`cargo test -p cthubd --features ts export_ts`).
    const HUB_REGISTRY_TS: &str = include_str!("../../src/protocol/hub-gen/methods.ts");

    /// Métodos do escopo `ui` do hub que a UI desktop não chama e por isso
    /// ficam fora de [`HUB_METHODS`]. Ao passar a chamar um deles pela ponte,
    /// mova-o para a allowlist.
    const HUB_NOT_EXPOSED: &[&str] = &[
        // Leva qualquer método de ambiente sem passar pela allowlist.
        "hub.env.call",
        "hub.autopilot.events",
        "hub.backup.remote.list",
        "hub.quarantine.list",
    ];

    /// Os métodos do escopo `ui` do registro gerado (`HUB_METHOD_SCOPES.ui`).
    fn hub_ui_scope() -> Vec<&'static str> {
        let start = HUB_REGISTRY_TS
            .find("  ui: [")
            .expect("HUB_METHOD_SCOPES.ui no registro gerado");
        let block = &HUB_REGISTRY_TS[start..];
        let block = &block[..block.find("],").expect("fim do escopo ui")];
        block
            .split('"')
            .skip(1)
            .step_by(2)
            .filter(|m| m.starts_with("hub."))
            .collect()
    }

    /// Todo método novo do escopo `ui` do hub exige uma decisão: liberar na
    /// allowlist ou declarar em `HUB_NOT_EXPOSED`. Sem isto, uma tela nova
    /// recebe "método fora da allowlist do hub" só no app (os testes da UI
    /// usam a API falsa, que não passa pela ponte).
    #[test]
    fn escopo_ui_do_hub_tem_decisao_na_allowlist() {
        let scope = hub_ui_scope();
        assert!(scope.contains(&"hub.info"), "registro mal lido: {scope:?}");
        for m in &scope {
            let allowed = HUB_METHODS.contains(m);
            let excluded = HUB_NOT_EXPOSED.contains(m);
            assert!(
                allowed || excluded,
                "{m} está no escopo ui do hub, mas nem em HUB_METHODS nem em HUB_NOT_EXPOSED"
            );
            assert!(
                !(allowed && excluded),
                "{m} liberado e excluído ao mesmo tempo"
            );
        }
        for m in HUB_NOT_EXPOSED {
            assert!(
                scope.contains(m),
                "{m} saiu do registro: tire de HUB_NOT_EXPOSED"
            );
        }
    }

    /// Arquivos de `ui/src` que não chamam o hub pela ponte: testes, o
    /// registro gerado (`protocol/`) e a API falsa.
    fn fora_da_varredura(path: &std::path::Path) -> bool {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        name.contains(".test.")
            || path.components().any(|c| c.as_os_str() == "protocol")
            || path.ends_with("api/fake.ts")
    }

    /// Métodos passados como literal a `hubCall("hub.…")` (inclusive com
    /// genérico e quebra de linha) no texto de um arquivo da UI.
    fn hub_calls_fixas(src: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = src;
        while let Some(i) = rest.find("hubCall") {
            rest = &rest[i + "hubCall".len()..];
            let Some(p) = rest.find('(') else { break };
            let args = rest[p + 1..].trim_start();
            if let Some(lit) = args.strip_prefix('"') {
                if let Some(end) = lit.find('"') {
                    if lit[..end].starts_with("hub.") {
                        out.push(lit[..end].to_string());
                    }
                }
            }
        }
        out
    }

    fn varrer(dir: &std::path::Path, found: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).expect("ler ui/src") {
            let path = entry.expect("entrada").path();
            if fora_da_varredura(&path) {
                continue;
            }
            if path.is_dir() {
                varrer(&path, found);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("ts" | "tsx")
            ) {
                let src = std::fs::read_to_string(&path).expect("ler arquivo da UI");
                for m in hub_calls_fixas(&src) {
                    found.push((m, path.display().to_string()));
                }
            }
        }
    }

    /// Todo `hubCall("hub.…")` com nome fixo em `ui/src` precisa estar em
    /// `HUB_METHODS`; senão a tela só quebra no app desktop.
    #[test]
    fn hub_calls_da_ui_estao_na_allowlist() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src");
        let mut found = Vec::new();
        varrer(&root, &mut found);
        assert!(
            found.iter().any(|(m, _)| m == "hub.info"),
            "varredura não achou hubCall: {found:?}"
        );
        let faltando: Vec<_> = found
            .iter()
            .filter(|(m, _)| !HUB_METHODS.contains(&m.as_str()))
            .collect();
        assert!(
            faltando.is_empty(),
            "a UI chama método fora de HUB_METHODS: {faltando:?}"
        );
    }

    #[tokio::test]
    async fn conexoes_do_hub_passam_pela_ponte() {
        let b = bridge();
        for m in [
            "hub.connections.list",
            "hub.connections.add",
            "hub.connections.update",
            "hub.connections.delete",
            "hub.connections.test",
        ] {
            let e = hub_generic(&b, "hub", m, json!({})).await.unwrap_err();
            assert_eq!(e.code, crate::bridge::BRIDGE_INVALID_PARAMS, "{m}: {e:?}");
        }
    }
}
