//! Pull da configuração hub → ambiente (spec do hub como plano de controle
//! §4; issue #177).
//!
//! O ambiente pede `GET <hub_url>/sync/config?since=<config_rev>` com o token
//! de sync e o `X-Ctower-Env-Id`, grava a resposta no `ledger.db` como cache
//! somente leitura e aplica as atribuições: clona ou valida o clone em
//! `repo_path` (vazio = `<repos_root>/<repo>`) e relata o resultado pelo
//! outbox (`project_location` com `state`, `error` e `applied_rev`). Gravar
//! o cache nunca põe fotografia de projeto no outbox; só o relato sobe.
//!
//! - roda no boot, a cada `config_pull_interval_secs` e sob demanda
//!   (`hub.sync.now`, `ctower hub sync`), com o mesmo backoff do envio. O
//!   hub também avisa pelo canal (`hub.config.changed`, #165) quando um
//!   secret ou variável muda, e o laço puxa na hora;
//! - quando a entrega de secrets regrava o cache, o mascaramento das sessões
//!   vivas ganha os valores novos antes da troca (`Sessions::premask`, #320:
//!   o valor novo nunca fica legível sem máscara) e é refeito depois
//!   (`Sessions::refresh_masks`, #165);
//! - o pull só grava o cache (rápido, limitado pelo timeout do HTTP). A
//!   aplicação (clone, que pode demorar) roda à parte, numa thread
//!   disparada depois do pull, uma por vez: nem o pull seguinte nem o envio
//!   do outbox esperam por um clone;
//! - hub fora do ar: o cache fica como está e continua valendo; passado
//!   `secrets_max_age_hours` desde o último pull bem-sucedido,
//!   `env.info.hub_config.stale` liga e o spawn avisa (#166);
//! - `404` em `/sync/config` = hub anterior ao pull (migração da #182): não
//!   é erro, e os projetos locais legados continuam valendo até o primeiro
//!   pull que responder;
//! - secrets (#184): o pull manda a chave pública do ambiente
//!   (`X-Ctower-Env-Pubkey`, de `<config>/env.key`) e grava a entrega do hub,
//!   quando vem, em `<data>/secrets-cache.age` (veja `crate::env_secrets`).

use crate::checkout::{ensure_checkout, expand_home, follow_renamed_origin};
use crate::hub_sync::{status_error, HubSender, MAX_BACKOFF};
use ct_http::sync::{
    ConfigProject, ConfigReply, ConfigResponse, AGENT_TOKEN_REQUEST_HEADER, ENV_ID_HEADER,
    ENV_PUBKEY_HEADER,
};
use ct_ledger::{Ledger, LocationState};
use ct_sync::GithubSync;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Padrão de `config_pull_interval_secs`.
pub const PULL_EVERY: Duration = Duration::from_secs(60);

/// Como o ambiente aplica a configuração.
#[derive(Clone)]
pub struct ConfigOptions {
    /// Raiz dos clones das atribuições sem `repo_path` (`repos_root`).
    pub repos_root: PathBuf,
    /// Intervalo do pull com o hub no ar.
    pub pull_every: Duration,
    /// `gh` e token do GitHub do ambiente para clonar; `None` = `gh` sem token.
    pub github: Option<Arc<GithubSync>>,
    /// `config.toml` do ambiente: o `[credentials]` vira `[connections]` no
    /// primeiro pull com conexões (#237). `None` = sem conversão.
    pub config_file: Option<PathBuf>,
    /// `[credentials]` em uso no daemon: depois da conversão, fica só o que
    /// sobrou no arquivo (#267). `None` = nada em memória a acompanhar.
    pub credentials: Option<ct_core::SharedCredentials>,
}

impl Default for ConfigOptions {
    fn default() -> Self {
        ConfigOptions {
            repos_root: PathBuf::from(expand_home("~/projetos")),
            pull_every: PULL_EVERY,
            github: None,
            config_file: None,
            credentials: None,
        }
    }
}

/// Liga as conexões (#237) à configuração que chegou: converte o
/// `[credentials]` (se o hub mandou conexões) e avisa o que falta nas
/// conexões dos projetos, com as sobrescritas do ambiente. O cadastro não
/// muda: o runtime lê a conexão (`SharedCredentials::resolve`, #277).
/// Devolve as sobrescritas (o pull as põe em uso em todo pull, inclusive o
/// sem mudança). Falha de leitura ou conversão só registra aviso: o pull
/// segue.
///
/// Depois da conversão, `credentials` (as sobrescritas por projeto em uso no
/// daemon) passa a ser o que sobrou em `[credentials]` (#267): o que foi
/// para `[connections]` não volta por cima da sobrescrita da conexão.
fn apply_connections(
    cfg: &ConfigResponse,
    config_file: Option<&Path>,
    credentials: Option<&ct_core::SharedCredentials>,
) -> ct_core::ConnectionOverrides {
    use ct_core::provider::Connection;
    let overrides = match (config_file, &cfg.connections) {
        (Some(path), Some(conns)) => {
            let links: Vec<ct_core::ProjectConnections> = cfg
                .projects
                .iter()
                .flatten()
                .map(|p| {
                    let name = |id: Option<i64>| -> Option<String> {
                        let id = id?;
                        conns
                            .iter()
                            .find(|c: &&Connection| c.id == id)
                            .map(|c| c.name.clone())
                    };
                    ct_core::ProjectConnections {
                        owner: p.owner.clone(),
                        repo: p.repo.clone(),
                        tracker: name(match &p.tracker {
                            ct_core::TrackerConfig::Jira(j) => j.connection,
                            _ => None,
                        }),
                        forge: name(match &p.forge {
                            ct_core::ForgeConfig::Gitlab(g) => g.connection,
                            _ => None,
                        }),
                    }
                })
                .collect();
            match crate::env_config::convert_credentials_file(path, &links) {
                Ok((o, left, warnings)) => {
                    for w in warnings {
                        tracing::warn!("conexões: {w}");
                    }
                    if let Some(c) = credentials {
                        if c.snapshot() != left {
                            c.replace(left);
                        }
                    }
                    o
                }
                Err(e) => {
                    tracing::warn!("conexões: conversão do config.toml falhou: {e}");
                    crate::env_config::read_connection_overrides(path)
                }
            }
        }
        (Some(path), None) => crate::env_config::read_connection_overrides(path),
        (None, _) => Default::default(),
    };
    // Sem mudança, `cfg` não traz projetos: os avisos saem do cache depois
    // da gravação (`Ledger::connection_warnings`).
    if cfg.changed {
        for w in ct_ledger::connection_warnings(cfg, &overrides) {
            tracing::warn!("conexões: {w}");
        }
    }
    overrides
}

/// Migração do `github.token` do ambiente (#276), no boot e a cada pull: as
/// conexões GitHub que os projetos atribuídos usam (a referenciada ou a
/// `github` padrão, das conexões do último pull) ganham a sobrescrita que lê
/// o token ([`crate::env_config::migrate_github_token`]). Devolve as
/// sobrescritas novas; `None` = nada mudou (ou falhou, com aviso no log).
pub fn migrate_github_token(
    ledger: &ct_ledger::Ledger,
    config_file: &Path,
    dirs: &ct_sessions::Dirs,
) -> Option<ct_core::ConnectionOverrides> {
    let token = dirs.github_token_file();
    if !token.exists() {
        return None;
    }
    let names = match github_connection_names(ledger) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("conexões: migração do github.token sem os projetos: {e}");
            return None;
        }
    };
    match crate::env_config::migrate_github_token(
        config_file,
        &token,
        &dirs.github_env_token_file(),
        &names,
    ) {
        Ok(Some(o)) => {
            tracing::info!(
                "conexões: github.token do ambiente migrado para a sobrescrita de {}",
                names.join(", ")
            );
            Some(o)
        }
        Ok(None) => None,
        Err(e) => {
            tracing::warn!("conexões: migração do github.token falhou: {e}");
            None
        }
    }
}

/// Nomes das conexões GitHub em uso pelos projetos atribuídos, sem repetir.
fn github_connection_names(ledger: &ct_ledger::Ledger) -> ct_ledger::Result<Vec<String>> {
    let (conns, _) = ledger.hub_connections()?;
    let mut names: Vec<String> = ledger
        .list_projects()?
        .iter()
        .filter_map(|p| {
            ct_core::provider::project_connection(
                &p.tracker,
                &p.forge,
                ct_core::provider::ProviderKind::Github,
                &conns,
            )
        })
        .map(|c| c.name.clone())
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// Estado do pull para `env.info` (`hub_config`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HubConfigStatus {
    /// O ambiente tem `hub_url` e `hub.token`.
    pub linked: bool,
    /// `config_rev` do cache local; `None` = nunca puxou.
    pub config_rev: Option<i64>,
    /// Quando o hub respondeu ao último pull (base da idade do cache).
    pub pulled_at: Option<i64>,
    /// Idade do cache em ms, no momento da resposta.
    pub age_ms: Option<i64>,
    /// Limite de idade (`secrets_max_age_hours`) em ms; `None` = sem aviso.
    pub max_age_ms: Option<i64>,
    /// A configuração (e os secrets do cache) passou do limite de idade: as
    /// sessões novas sobem com o cache, com aviso (#166).
    pub stale: bool,
    pub last_attempt_at: Option<i64>,
    pub last_error: Option<String>,
    /// Falhas seguidas (base do backoff).
    pub failures: u32,
    /// O hub respondeu `404` em `/sync/config`: é anterior ao pull, e os
    /// projetos locais legados continuam valendo.
    pub legacy_hub: bool,
    /// Há token de agente gravado (`hub-agent.token`): o gestor de projetos
    /// pode rodar neste ambiente (spec do gestor §6.1).
    #[serde(default)]
    pub agent_token: bool,
}

/// Resultado de um pull (dentro de `hub.sync.now`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ConfigPullResult {
    /// O hub respondeu (ou é um hub antigo, com `404`).
    pub ok: bool,
    /// A configuração mudou desde o último pull.
    pub changed: bool,
    pub config_rev: Option<i64>,
    /// `owner/repo` que entraram, mudaram ou saíram do cache.
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub unassigned: Vec<String>,
    /// Atribuições a aplicar (clone ou validação), disparadas em segundo
    /// plano depois do pull; o relato vai ao hub no envio seguinte.
    pub pending_applies: usize,
    pub error: Option<String>,
    pub legacy_hub: bool,
    /// Entradas (secrets e variáveis) recebidas neste pull e gravadas no
    /// cache do ambiente; `None` = o hub não entregou (sem mudança ou hub
    /// anterior à #184), e o cache ficou como estava.
    pub secrets: Option<usize>,
}

/// Estado em memória do pull.
#[derive(Debug, Default)]
pub(crate) struct PullState {
    last_attempt_at: Option<i64>,
    last_error: Option<String>,
    failures: u32,
    legacy_hub: bool,
}

/// `repo_path` da atribuição: vazio = `<repos_root>/<repo>`; `~` expandido.
pub fn resolve_repo_path(repos_root: &Path, p: &ConfigProject) -> String {
    let path = p.repo_path.trim();
    if path.is_empty() {
        repos_root.join(&p.repo).display().to_string()
    } else {
        expand_home(path)
    }
}

/// `hub_config` do `env.info`. Sem envio configurado: `linked = false`, com
/// o que o cache tiver. `max_age`: limite de idade da configuração
/// (`secrets_max_age_hours`).
pub fn status(
    sender: Option<&HubSender>,
    ledger: &Ledger,
    max_age: Option<Duration>,
) -> HubConfigStatus {
    let mut st = match sender {
        Some(s) => {
            let p = s.pull_state();
            HubConfigStatus {
                linked: true,
                last_attempt_at: p.last_attempt_at,
                last_error: p.last_error.clone(),
                failures: p.failures,
                legacy_hub: p.legacy_hub,
                ..Default::default()
            }
        }
        None => HubConfigStatus::default(),
    };
    st.config_rev = ledger.hub_config_rev().ok().flatten();
    st.pulled_at = ledger.hub_config_pulled_at().ok().flatten();
    st.age_ms = st.pulled_at.map(|t| (ct_core::now_ms() - t).max(0));
    st.max_age_ms = max_age.map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    st.stale = st.linked && matches!((st.age_ms, st.max_age_ms), (Some(a), Some(m)) if a > m);
    st
}

impl HubSender {
    fn pull_state(&self) -> std::sync::MutexGuard<'_, PullState> {
        self.pull.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Puxa a configuração e grava o cache, sem aplicar as atribuições (veja
    /// [`HubSender::apply_assignments`]). Um pull por vez. Síncrono: chame
    /// fora do runtime.
    pub fn pull_config(&self) -> ConfigPullResult {
        let _one = self.pull_lock.lock().unwrap_or_else(|e| e.into_inner());
        let now = ct_core::now_ms();
        let mut out = ConfigPullResult::default();
        match self.fetch_and_cache() {
            Ok(Some((cfg, applied, secrets))) => {
                if secrets.is_some() {
                    self.sessions.refresh_masks();
                }
                out.ok = true;
                out.secrets = secrets;
                out.changed = cfg.changed;
                out.config_rev = Some(cfg.config_rev);
                out.added = applied.added;
                out.updated = applied.updated;
                out.unassigned = applied.unassigned;
            }
            Ok(None) => {
                out.ok = true;
                out.legacy_hub = true;
            }
            Err(e) => out.error = Some(e),
        }
        {
            let mut st = self.pull_state();
            st.last_attempt_at = Some(now);
            st.legacy_hub = out.legacy_hub;
            match &out.error {
                None => {
                    st.last_error = None;
                    st.failures = 0;
                }
                Some(e) => {
                    st.last_error = Some(e.clone());
                    st.failures = st.failures.saturating_add(1);
                }
            }
        }
        {
            let l = self.sessions.ledger();
            if out.config_rev.is_none() {
                out.config_rev = l.hub_config_rev().ok().flatten();
            }
            out.pending_applies = l.pending_applies().map(|p| p.len()).unwrap_or(0);
        }
        if !(out.added.is_empty() && out.updated.is_empty() && out.unassigned.is_empty()) {
            self.sessions.notify(
                "projects_changed",
                json!({ "config_rev": out.config_rev, "added": out.added,
                        "updated": out.updated, "unassigned": out.unassigned }),
            );
        }
        out
    }

    /// `Ok(None)` = hub antigo (`404`): nada muda no ledger.
    fn fetch_and_cache(
        &self,
    ) -> Result<Option<(ConfigResponse, ct_ledger::ConfigApplied, Option<usize>)>, String> {
        let (env_id, since, epoch) = {
            let l = self.sessions.ledger();
            let e = |r: ct_ledger::Result<Option<i64>>| r.map_err(|e| e.to_string());
            // Cache sem as conexões (anterior à #237 reaplicada): pede o
            // conjunto completo, que as traz.
            let cached = l.hub_connections_cached().map_err(|e| e.to_string())?;
            (
                l.env_id().to_string(),
                e(l.hub_config_rev())?.filter(|_| cached),
                e(l.hub_config_epoch())?,
            )
        };
        let mut url = format!("{}/sync/config", self.target.url.trim_end_matches('/'));
        if let (Some(rev), Some(epoch)) = (since, epoch) {
            url.push_str(&format!("?since={rev}&epoch={epoch}"));
        }
        // Sem a chave do ambiente, o pull segue, só sem entrega de secrets.
        let pubkey = match self.env_cache.public_key() {
            Ok(k) => Some(k.to_string()),
            Err(e) => {
                tracing::warn!("secrets: chave do ambiente indisponível ({e}); pull sem secrets");
                None
            }
        };
        let local = ct_http::sync::VersionInfo::local();
        let mut req = self
            .agent
            .get(&url)
            .set("Authorization", &format!("Bearer {}", self.target.token))
            .set(ENV_ID_HEADER, &env_id)
            .set(ct_http::sync::PROTOCOL_HEADER, &local.protocol)
            .set(ct_http::sync::VERSION_HEADER, &local.version);
        if let Some(k) = &pubkey {
            req = req.set(ENV_PUBKEY_HEADER, k);
            // Sem token de agente, o hub manda um, cifrado para a chave
            // (#341).
            if crate::hub_sync::agent_token(&self.sessions.config().dirs).is_none() {
                req = req.set(AGENT_TOKEN_REQUEST_HEADER, "1");
            }
        }
        let reply: ConfigReply = match req.call() {
            Ok(r) => r
                .into_json()
                .map_err(|e| format!("resposta inválida do hub: {e}"))?,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(ureq::Error::Status(code, r)) => {
                return Err(status_error(code, &r.into_string().unwrap_or_default()))
            }
            Err(ureq::Error::Transport(t)) => return Err(format!("hub inacessível: {t}")),
        };
        // Secrets antes do cache da configuração: se a gravação falhar, o
        // `config_rev` local não avança e o hub entrega de novo no próximo
        // pull. Os erros nunca citam valores.
        let secrets = match &reply.secrets {
            Some(b64) => {
                let s = ct_secrets::decode_delivery(b64)
                    .and_then(|blob| {
                        // A máscara das sessões vivas ganha os valores da
                        // entrega antes de o cache trocar (#320): o `ctower
                        // secret get` lê o cache, e o valor novo não pode
                        // sair legível e ainda sem máscara. O
                        // `refresh_masks` do `pull_config` vem depois.
                        let incoming =
                            ct_secrets::EnvSecrets::open(&blob, &self.env_cache.ensure_key()?)?;
                        self.sessions.premask(&incoming);
                        self.env_cache.store(&blob)
                    })
                    .map_err(|e| format!("cache de secrets: {e}"))?;
                #[cfg(test)]
                tests::after_secrets_store();
                tracing::info!(
                    "hub: secrets entregues ({} entrada(s), configuração {})",
                    s.entries().len(),
                    s.config_rev()
                );
                Some(s.entries().len())
            }
            None => None,
        };
        if let Some(b64) = &reply.agent_token {
            // Falha aqui não derruba o pull: sem o arquivo, o próximo pede
            // de novo. Os erros nunca citam o token.
            match self.store_agent_token(b64) {
                Ok(()) => tracing::info!("hub: token de agente recebido"),
                Err(e) => tracing::warn!("hub: token de agente não gravado: {e}"),
            }
        }
        let cfg = reply.config;
        let overrides = apply_connections(
            &cfg,
            self.config.config_file.as_deref(),
            self.config.credentials.as_ref(),
        );
        let root = self.config.repos_root.clone();
        let ledger = self.sessions.ledger();
        let applied = ledger
            .apply_hub_config(&cfg, |p| resolve_repo_path(&root, p))
            .map_err(|e| e.to_string())?;
        // O `github.token` do ambiente vira sobrescrita da conexão GitHub
        // (#276), com os projetos e as conexões já gravados.
        let overrides = match self.config.config_file.as_deref() {
            Some(path) => migrate_github_token(&ledger, path, &self.sessions.config().dirs)
                .unwrap_or(overrides),
            None => overrides,
        };
        // Em todo pull: a sobrescrita editada no config.toml vale sem mudança
        // no hub. Com mudança, os avisos já saíram acima.
        match ledger.connection_warnings(&overrides) {
            Ok(avisos) if !cfg.changed => {
                for w in avisos {
                    tracing::warn!("conexões: {w}");
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("conexões: avisos do cache indisponíveis: {e}"),
        }
        // As conexões e a sobrescrita em uso no daemon: delas sai a fonte de
        // credencial de cada projeto no sync e nas sessões (#274).
        match ledger.hub_connections() {
            Ok((conns, _)) => self
                .sessions
                .config()
                .credentials
                .set_connections(conns, overrides),
            Err(e) => tracing::warn!("conexões: cache não lido: {e}"),
        }
        if !applied.is_empty() {
            tracing::info!(
                "hub: configuração {} (entraram {:?}, mudaram {:?}, saíram {:?})",
                cfg.config_rev,
                applied.added,
                applied.updated,
                applied.unassigned
            );
        }
        Ok(Some((cfg, applied, secrets)))
    }

    /// Decifra o token de agente entregue pelo hub (#341) e o grava em
    /// `hub-agent.token` (0600).
    fn store_agent_token(&self, b64: &str) -> Result<(), String> {
        let key = self.env_cache.ensure_key().map_err(|e| e.to_string())?;
        let token = ct_secrets::open_agent_token(b64, &key).map_err(|e| e.to_string())?;
        if token.is_empty() || token.chars().any(char::is_whitespace) {
            return Err("formato inesperado".into());
        }
        let path = self.sessions.config().dirs.hub_agent_token_file();
        ct_core::files::write_private_atomic(&path, format!("{}\n", token.as_str()).as_bytes())
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Puxa de `GET /sync/done` os work items `concluido` no hub e troca o
    /// cache do ledger (#298). Hub antigo (`404`) = nada muda.
    pub fn pull_done(&self) -> Result<(), String> {
        let env_id = self.sessions.ledger().env_id().to_string();
        let url = format!("{}/sync/done", self.target.url.trim_end_matches('/'));
        let done: ct_http::sync::DoneResponse = match self
            .agent
            .get(&url)
            .set("Authorization", &format!("Bearer {}", self.target.token))
            .set(ENV_ID_HEADER, &env_id)
            .call()
        {
            Ok(r) => r
                .into_json()
                .map_err(|e| format!("resposta inválida do hub: {e}"))?,
            Err(ureq::Error::Status(404, _)) => return Ok(()),
            Err(ureq::Error::Status(code, r)) => {
                return Err(status_error(code, &r.into_string().unwrap_or_default()))
            }
            Err(ureq::Error::Transport(t)) => return Err(format!("hub inacessível: {t}")),
        };
        self.sessions
            .ledger()
            .apply_hub_done(&done)
            .map_err(|e| e.to_string())
    }

    /// Dispara a aplicação numa thread e volta na hora. Se já há uma
    /// aplicação em andamento, ela pega as pendências na próxima vez.
    pub fn spawn_apply(self: &Arc<Self>) {
        let s = Arc::clone(self);
        std::thread::spawn(move || s.apply_assignments(false));
    }

    /// Clona ou valida o clone das atribuições pendentes (nunca aplicadas,
    /// alteradas ou com erro, inclusive com o hub fora), sem segurar o ledger
    /// nem o pull durante o clone, e relata cada resultado pelo outbox. Uma
    /// aplicação por vez: com `wait = false` e outra em andamento, devolve
    /// `None`; senão, quantos relatos entraram. Síncrono.
    pub fn apply_assignments(&self, wait: bool) -> Option<usize> {
        self.apply_where(wait, false)
    }

    /// Só a validação das atribuições cujo clone já existe no disco (sem
    /// rede, rápida), na hora: o `sync_now` chama antes do envio, para o
    /// relato ir no mesmo lote. Os clones novos ficam para a aplicação em
    /// segundo plano. Com outra aplicação em andamento, `None`.
    pub fn apply_existing(&self) -> Option<usize> {
        self.apply_where(false, true)
    }

    fn apply_where(&self, wait: bool, only_existing: bool) -> Option<usize> {
        let _one = if wait {
            self.apply_lock.lock().unwrap_or_else(|e| e.into_inner())
        } else {
            match self.apply_lock.try_lock() {
                Ok(g) => g,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return None,
            }
        };
        let reports = self.apply_pending(only_existing);
        if reports > 0 {
            self.sessions
                .notify("projects_changed", json!({ "reports": reports }));
        }
        Some(reports)
    }

    fn apply_pending(&self, only_existing: bool) -> usize {
        let pending = match self.sessions.ledger().pending_applies() {
            Ok(p) if only_existing => p
                .into_iter()
                .filter(|p| Path::new(&p.repo_path).exists())
                .collect(),
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("hub: atribuições pendentes ilegíveis: {e}");
                return 0;
            }
        };
        let gh_bin = match &self.config.github {
            Some(g) => g.client().config().gh_bin.clone(),
            None => "gh".to_string(),
        };
        let mut reports = 0;
        for p in pending {
            let Some(rev) = p.config_rev else { continue };
            // O `gh repo clone` leva o token da conexão `github` do projeto
            // (#275); sem ele, o `gh` usa o próprio login.
            let token = match (&self.config.github, &p.forge) {
                (Some(g), ct_core::ForgeConfig::Github(_)) if !Path::new(&p.repo_path).exists() => {
                    g.client_for(&p)
                        .token()
                        .map_err(|e| {
                            tracing::warn!(
                                "hub: token do GitHub de {}/{} indisponível para o clone ({e}); \
                                 o gh usa o próprio login",
                                p.gh_owner,
                                p.gh_repo
                            )
                        })
                        .ok()
                }
                // No GitLab por HTTPS, o token da conexão do GitLab (#281);
                // sem ele, o git usa a credencial do ambiente.
                (_, ct_core::ForgeConfig::Gitlab(g))
                    if !Path::new(&p.repo_path).exists()
                        && g.clone_url.trim().starts_with("https://") =>
                {
                    self.sessions
                        .connection_token(&p, ct_core::provider::ProviderKind::Gitlab)
                        .map_err(|e| {
                            tracing::warn!(
                                "hub: token do GitLab de {}/{} indisponível para o clone ({e}); \
                                 o git usa a credencial do ambiente",
                                p.gh_owner,
                                p.gh_repo
                            )
                        })
                        .ok()
                }
                _ => None,
            };
            // `_projeto/` nasce ao aplicar a atribuição (#440). Sem
            // `docs_root`, com docs desligados ou inacessível, nada (aviso).
            self.sessions.ensure_project_docs(&p);
            // O repositório trocado no hub (#423): o clone e os worktrees
            // passam ao `origin` novo antes da conferência.
            let previous = self
                .sessions
                .ledger()
                .previous_repos(p.id)
                .unwrap_or_default();
            let r = follow_renamed_origin(&p.gh_owner, &p.gh_repo, &previous, &p.repo_path)
                .and_then(|moved| {
                    if moved {
                        tracing::info!(
                            "hub: origin de {} trocado para {}/{}",
                            p.repo_path,
                            p.gh_owner,
                            p.gh_repo
                        );
                    }
                    ensure_checkout(
                        &p.gh_owner,
                        &p.gh_repo,
                        &p.forge,
                        &self.sessions.project_connections(&p).gitlab_host(),
                        &p.repo_path,
                        &gh_bin,
                        token.as_deref(),
                    )
                });
            let (state, error) = match &r {
                Ok(()) => (LocationState::Ok, None),
                Err(e) => {
                    tracing::warn!(
                        "hub: atribuição de {}/{} em {} falhou: {e}",
                        p.gh_owner,
                        p.gh_repo,
                        p.repo_path
                    );
                    (LocationState::Error, Some(e.to_string()))
                }
            };
            match self
                .sessions
                .ledger()
                .record_apply(p.id, rev, state, error.as_deref())
            {
                Ok(true) => reports += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!("hub: relato de {}/{} falhou: {e}", p.gh_owner, p.gh_repo),
            }
            // Modo autônomo ligado e este é o ambiente dele (#181): a branch
            // de integração e o PR rascunho, a cada aplicação (o modo mudar
            // muda o `rev`). A falha vira relato `error` e não impede nada.
            if r.is_ok() && p.autonomy.enabled && p.autonomy_runner {
                let pr = self
                    .config
                    .github
                    .as_deref()
                    .map(|g| g as &dyn ct_sessions::autonomy::PrOpener);
                match self.sessions.autonomy_setup(p.id, pr) {
                    Ok(r) => {
                        if r.state != ct_core::AutonomyState::Ok {
                            tracing::warn!(
                                "hub: modo autônomo de {}/{}: {}",
                                p.gh_owner,
                                p.gh_repo,
                                r.message.unwrap_or_default()
                            );
                        }
                        reports += 1;
                    }
                    Err(e) => tracing::warn!(
                        "hub: modo autônomo de {}/{} falhou: {e}",
                        p.gh_owner,
                        p.gh_repo
                    ),
                }
            }
        }
        reports
    }

    /// Faz o laço do pull rodar já (`hub.config.changed`). Vários avisos
    /// antes do pull viram um só.
    pub fn wake_pull(&self) {
        self.pull_wake.notify_one();
    }

    /// Espera até o próximo pull: `pull_every` com o hub no ar, dobrando a
    /// cada falha seguida até `MAX_BACKOFF` (ou `pull_every`, se maior).
    pub fn next_pull_delay(&self) -> Duration {
        let failures = self.pull_state().failures;
        let every = self.config.pull_every;
        every
            .checked_mul(1u32 << failures.min(16))
            .unwrap_or(MAX_BACKOFF)
            .min(MAX_BACKOFF.max(every))
    }
}

/// Laço do pull no daemon: no boot e depois a cada `pull_every`, com backoff.
/// Cada pull dispara a aplicação em segundo plano.
pub fn spawn_puller(sender: Arc<HubSender>) {
    tokio::spawn(async move {
        loop {
            let s = Arc::clone(&sender);
            match tokio::task::spawn_blocking(move || s.pull_config()).await {
                Ok(r) => {
                    if let Some(e) = &r.error {
                        tracing::warn!("hub: pull da configuração falhou: {e}");
                    } else if r.legacy_hub {
                        tracing::debug!(
                            "hub sem /sync/config (anterior ao pull): projetos locais mantidos"
                        );
                    }
                }
                Err(e) => tracing::warn!("hub: pull da configuração falhou: {e}"),
            }
            let s = Arc::clone(&sender);
            match tokio::task::spawn_blocking(move || s.pull_done()).await {
                Ok(Err(e)) => tracing::warn!("hub: pull dos concluídos falhou: {e}"),
                Err(e) => tracing::warn!("hub: pull dos concluídos falhou: {e}"),
                Ok(Ok(())) => {}
            }
            sender.spawn_apply();
            tokio::select! {
                _ = tokio::time::sleep(sender.next_pull_delay()) => {}
                _ = sender.pull_wake.notified() => {
                    tracing::info!("hub: configuração mudou; pull antecipado");
                }
            }
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hub_sync::{HubSyncResult, HubTarget};
    use crate::test_util::{serve_hub, Srv};
    use ct_hub_store::{AssignmentFilter, AssignmentState, Hub, HubProjectPatch, SharedHub};
    use ct_sessions::test_support::{git_in, FakeClaude};
    use std::cell::RefCell;

    thread_local! {
        /// Gancho entre a gravação do cache de secrets e o resto do pull
        /// (#320), só na thread que o registrou.
        static AFTER_SECRETS_STORE: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    }

    /// Roda `f` no pull desta thread logo depois de gravar o cache de
    /// secrets, até o fim de `body`.
    pub(crate) fn with_after_secrets_store<T>(
        f: impl Fn() + 'static,
        body: impl FnOnce() -> T,
    ) -> T {
        AFTER_SECRETS_STORE.with(|h| *h.borrow_mut() = Some(Box::new(f)));
        let out = body();
        AFTER_SECRETS_STORE.with(|h| *h.borrow_mut() = None);
        out
    }

    pub(super) fn after_secrets_store() {
        AFTER_SECRETS_STORE.with(|h| {
            if let Some(f) = h.borrow().as_ref() {
                f();
            }
        });
    }

    const DEMO: (&str, &str) = ("deep-ion-ai", "demo");

    fn new_hub() -> SharedHub {
        let hub = Hub::open_in_memory().unwrap();
        for repo in ["demo", "outro"] {
            hub.add_project(&ct_hub_store::NewHubProject {
                owner: "deep-ion-ai".into(),
                repo: repo.into(),
                name: repo.into(),
                base_branch: "develop".into(),
                protected_branches: vec!["develop".into(), "main".into()],
            })
            .unwrap();
        }
        SharedHub::new(hub)
    }

    /// `cthubd` de verdade no listener (preso até aqui, sem corrida de porta).
    async fn hub_up(hub: &SharedHub) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        serve_hub(hub.clone(), listener).await;
        url
    }

    /// Ambiente com o clone do projeto de teste apontando para o GitHub, e
    /// um `gh` que falha (nenhum teste clona da rede).
    fn env() -> Srv {
        let srv = Srv::new(FakeClaude::exit(0));
        git_in(
            &srv.env.repo,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:deep-ion-ai/demo.git",
            ],
        );
        srv
    }

    fn sender(srv: &Srv, url: &str, token: &str) -> Arc<HubSender> {
        sender_with(srv, url, token, "echo 'gh: sem rede no teste' >&2\nexit 1")
    }

    /// `gh` falso com o corpo `script` (nenhum teste clona da rede).
    fn sender_with(srv: &Srv, url: &str, token: &str, script: &str) -> Arc<HubSender> {
        let bin = srv.env.tmp.path().join("gh-falso");
        std::fs::write(&bin, format!("#!/bin/sh\n{script}\n")).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let client = ct_gh::GhClient::new(
            ct_gh::GhConfig::new("http://127.0.0.1:1", bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let github = Arc::new(GithubSync::new(srv.env.sessions.sync_handle(), client));
        Arc::new(
            HubSender::new(
                srv.env.sessions.clone(),
                HubTarget {
                    url: url.to_string(),
                    token: token.to_string(),
                },
                Duration::from_secs(5),
            )
            .with_config(ConfigOptions {
                repos_root: srv.env.tmp.path().join("projetos"),
                pull_every: Duration::from_secs(60),
                github: Some(github),
                config_file: None,
                credentials: None,
            }),
        )
    }

    async fn pull(s: &Arc<HubSender>) -> ConfigPullResult {
        let s = Arc::clone(s);
        tokio::task::spawn_blocking(move || s.pull_config())
            .await
            .unwrap()
    }

    /// Aplicação das atribuições, esperando a que estiver em andamento.
    async fn apply(s: &Arc<HubSender>) -> usize {
        let s = Arc::clone(s);
        tokio::task::spawn_blocking(move || s.apply_assignments(true).unwrap())
            .await
            .unwrap()
    }

    async fn sync_now(s: &Arc<HubSender>) -> HubSyncResult {
        let s = Arc::clone(s);
        tokio::task::spawn_blocking(move || s.sync_now())
            .await
            .unwrap()
    }

    fn estado(hub: &SharedHub, env_id: &str) -> Vec<(String, AssignmentState, Option<String>)> {
        hub.lock()
            .list_assignments(&AssignmentFilter {
                env: Some(env_id.into()),
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .map(|a| (a.gh_repo, a.state, a.error))
            .collect()
    }

    fn repos(srv: &Srv) -> Vec<String> {
        srv.env
            .sessions
            .ledger()
            .list_projects()
            .unwrap()
            .into_iter()
            .map(|p| p.gh_repo)
            .collect()
    }

    /// Docs do projeto (#440): o modelo vem do hub pelo pull e `_projeto/`
    /// nasce ao aplicar a atribuição; mudar o modelo no hub reaplica e cria
    /// as pastas novas, sem mexer no que já existe.
    #[tokio::test(flavor = "multi_thread")]
    async fn aplicar_atribuicao_cria_a_pasta_de_docs_do_projeto() {
        let hub = new_hub();
        let docs = |dirs: &[&str]| HubProjectPatch {
            docs: Some(ct_core::DocsConfig {
                enabled: true,
                project_dirs: dirs.iter().map(|d| d.to_string()).collect(),
                epic_dirs: vec!["prompts".into()],
            }),
            ..Default::default()
        };
        hub.lock()
            .update_project(DEMO.0, DEMO.1, &docs(&["analises"]))
            .unwrap();
        let tok = hub.lock().add_legacy_env_token("a").unwrap();
        let url = hub_up(&hub).await;
        let a = env();
        let env_a = a.env.sessions.ledger().env_id().to_string();
        let sa = sender(&a, &url, &tok);
        assert!(sync_now(&sa).await.error.is_none());
        let repo_a = a.env.repo.display().to_string();
        hub.lock()
            .add_assignment(DEMO.0, DEMO.1, &env_a, Some(&repo_a))
            .unwrap();
        let root = a.env.docs_root_up();

        assert!(pull(&sa).await.ok);
        let p = a.env.sessions.ledger().list_projects().unwrap().remove(0);
        assert!(p.docs.enabled);
        assert_eq!(apply(&sa).await, 1);
        let base = root.join("deep-ion-ai__demo/_projeto");
        assert!(base.join("analises").is_dir());
        std::fs::write(base.join("analises/nota.md"), "minha").unwrap();

        hub.lock()
            .update_project(DEMO.0, DEMO.1, &docs(&["analises", "specs"]))
            .unwrap();
        assert!(pull(&sa).await.ok);
        apply(&sa).await;
        assert!(base.join("specs").is_dir());
        assert_eq!(
            std::fs::read_to_string(base.join("analises/nota.md")).unwrap(),
            "minha"
        );
    }

    /// A fonte de credencial do projeto vem da conexão do hub (#274): o
    /// pull atualiza as conexões em uso no daemon, e o sync e as sessões
    /// passam a ver o secret da conexão; o cadastro só a referencia (#277).
    #[tokio::test(flavor = "multi_thread")]
    async fn pull_leva_a_fonte_da_conexao_ao_ambiente() {
        use ct_core::provider::{CredentialSource, ProviderKind};
        let hub = new_hub();
        let secret = CredentialSource::Secret {
            name: "JIRA_TOKEN_ACME".into(),
        };
        let conn = hub
            .lock()
            .add_connection(&ct_hub_store::NewConnection {
                name: "jira-acme".into(),
                kind: ProviderKind::Jira,
                endpoint: "https://jira.example.com".into(),
                credential: secret.clone(),
                options: serde_json::json!({}),
            })
            .unwrap();
        let arquivo = CredentialSource::File {
            path: "~/.config/acme/gitlab.token".into(),
        };
        let gl = hub
            .lock()
            .add_connection(&ct_hub_store::NewConnection {
                name: "gitlab-acme".into(),
                kind: ProviderKind::Gitlab,
                endpoint: "gitlab.example.com".into(),
                credential: arquivo.clone(),
                options: serde_json::json!({}),
            })
            .unwrap();
        hub.lock()
            .add_project_with(
                &ct_hub_store::NewHubProject {
                    owner: "acme".into(),
                    repo: "acme-web".into(),
                    name: "acme-web".into(),
                    base_branch: "main".into(),
                    protected_branches: vec!["main".into()],
                },
                &ct_hub_store::ProjectProvider {
                    tracker: ct_core::TrackerConfig::Jira(ct_core::JiraConfig {
                        connection: Some(conn.id),
                        project_key: "ACME".into(),
                        active_sprint_only: true,
                        ..Default::default()
                    }),
                    forge: ct_core::ForgeConfig::Gitlab(ct_core::GitlabConfig {
                        connection: Some(gl.id),
                        path: "acme/acme-web".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        let tok = hub.lock().add_legacy_env_token("a").unwrap();
        let url = hub_up(&hub).await;
        let a = env();
        let env_a = a.env.sessions.ledger().env_id().to_string();
        let sa = sender(&a, &url, &tok);
        assert!(sync_now(&sa).await.error.is_none());
        let repo_a = a.env.tmp.path().join("acme-web").display().to_string();
        hub.lock()
            .add_assignment("acme", "acme-web", &env_a, Some(&repo_a))
            .unwrap();
        assert!(pull(&sa).await.ok);
        let p = a
            .env
            .sessions
            .ledger()
            .list_projects()
            .unwrap()
            .into_iter()
            .find(|p| p.gh_repo == "acme-web")
            .expect("projeto do hub no cache");
        // O cadastro só referencia a conexão; o prefixo da sessão sai dela
        // (#277)...
        assert_eq!(p.tracker.jira().unwrap().connection, Some(conn.id));
        let conns = a.env.sessions.project_connections(&p);
        assert_eq!(
            conns.jira_prefix(),
            r#"JIRA_API_TOKEN="$(ctower secret get JIRA_TOKEN_ACME)" jira"#
        );
        assert_eq!(conns.gitlab_host(), "gitlab.example.com");
        // ...e o resolvedor do ambiente, a fonte da conexão.
        let s = a.env.sessions.jira_source(&p).unwrap();
        assert_eq!((s.source, s.from_env), (secret, false));
        assert_eq!(a.env.sessions.gitlab_source(&p).unwrap().source, arquivo);
    }

    /// O pull só traz os projetos atribuídos, a atribuição aplicada continua
    /// aplicada depois de pulls e envios repetidos (e do resync), e mudar a
    /// `base_branch` no hub chega sem reiniciar.
    #[tokio::test(flavor = "multi_thread")]
    async fn pull_so_dos_atribuidos_aplica_e_relata() {
        let hub = new_hub();
        let (tok_a, tok_b) = {
            let h = hub.lock();
            (
                h.add_legacy_env_token("a").unwrap(),
                h.add_legacy_env_token("b").unwrap(),
            )
        };
        let url = hub_up(&hub).await;
        let a = env();
        let b = env();
        let (env_a, env_b) = (
            a.env.sessions.ledger().env_id().to_string(),
            b.env.sessions.ledger().env_id().to_string(),
        );
        let sa = sender(&a, &url, &tok_a);
        let sb = sender(&b, &url, &tok_b);
        // Primeiro envio: o hub conhece os dois ambientes.
        assert!(sync_now(&sa).await.error.is_none());
        assert!(sync_now(&sb).await.error.is_none());
        let repo_a = a.env.repo.display().to_string();
        {
            let h = hub.lock();
            h.add_assignment(DEMO.0, DEMO.1, &env_a, Some(&repo_a))
                .unwrap();
            // `repo_path` vazio: `<repos_root>/outro`, que não existe (clona).
            h.add_assignment(DEMO.0, "outro", &env_b, None).unwrap();
        }
        assert_eq!(estado(&hub, &env_a)[0].1, AssignmentState::Pending);

        let r = sync_now(&sa).await;
        assert!(r.ok, "{r:?}");
        let c = r.config.unwrap();
        assert!(c.ok && c.changed && c.error.is_none(), "{c:?}");
        assert_eq!(c.updated, vec!["deep-ion-ai/demo"]);
        assert_eq!(c.pending_applies, 1);
        // A aplicação roda à parte; o relato sobe no envio seguinte.
        apply(&sa).await;
        assert!(sync_now(&sa).await.ok);
        // Só o atribuído a este ambiente; o legado casado mantém o id.
        assert_eq!(repos(&a), vec!["demo"]);
        let p = a
            .env
            .sessions
            .ledger()
            .get_project(a.env.project_id)
            .unwrap();
        // O `rev` da linha é o da atribuição; o do cache, o do hub.
        let hub_rev = hub.lock().config_rev().unwrap();
        assert!(p.config_rev.unwrap() < hub_rev);
        assert_eq!(
            a.env.sessions.ledger().hub_config_rev().unwrap(),
            Some(hub_rev)
        );
        assert_eq!(p.location_state, Some(LocationState::Ok));
        assert_eq!(estado(&hub, &env_a)[0].1, AssignmentState::Applied);

        // Pulls e envios repetidos, resync: continua aplicada.
        for _ in 0..3 {
            let r = sync_now(&sa).await;
            assert!(r.ok, "{r:?}");
            let c = r.config.unwrap();
            assert!(!c.changed && c.pending_applies == 0, "{c:?}");
            assert_eq!(estado(&hub, &env_a)[0].1, AssignmentState::Applied);
        }
        a.env.sessions.ledger().enqueue_all().unwrap();
        assert!(sync_now(&sa).await.ok);
        assert_eq!(estado(&hub, &env_a)[0].1, AssignmentState::Applied);
        let day = Some(Duration::from_secs(24 * 3600));
        let st = status(Some(&sa), &a.env.sessions.ledger(), day);
        assert!(st.linked && st.last_error.is_none() && !st.legacy_hub);
        assert_eq!(st.config_rev, Some(hub_rev));
        assert!(st.pulled_at.is_some() && st.age_ms.is_some());
        assert_eq!((st.max_age_ms, st.stale), (Some(86_400_000), false));
        // Passou do limite (#166): `stale` liga; sem limite, nunca.
        std::thread::sleep(Duration::from_millis(5));
        let st = status(
            Some(&sa),
            &a.env.sessions.ledger(),
            Some(Duration::from_millis(1)),
        );
        assert!(st.stale, "{st:?}");
        assert!(!status(Some(&sa), &a.env.sessions.ledger(), None).stale);

        // `base_branch` mudou no hub: chega no próximo pull, sem reiniciar.
        hub.lock()
            .update_project(
                DEMO.0,
                DEMO.1,
                &HubProjectPatch {
                    base_branch: Some("main".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let novo_rev = hub.lock().config_rev().unwrap();
        let c = pull(&sa).await;
        assert!(c.changed && c.pending_applies == 1, "{c:?}");
        assert_eq!(apply(&sa).await, 1);
        let p = a
            .env
            .sessions
            .ledger()
            .get_project(a.env.project_id)
            .unwrap();
        assert_eq!(
            (p.base_branch.as_str(), p.config_rev),
            ("main", Some(novo_rev))
        );
        assert!(sync_now(&sa).await.ok);
        // O relato traz a revisão do projeto aplicada, e a atribuição segue aplicada.
        let a_hub = &hub
            .lock()
            .list_assignments(&AssignmentFilter::default())
            .unwrap()[0];
        assert_eq!(
            (a_hub.state, a_hub.applied_rev),
            (AssignmentState::Applied, Some(novo_rev))
        );

        // O ambiente B só vê o dele; o clone falhou e o erro chega ao hub.
        let r = sync_now(&sb).await;
        assert!(r.ok, "o erro do clone não é erro do sync: {r:?}");
        assert_eq!(repos(&b), vec!["outro"]);
        apply(&sb).await;
        assert!(sync_now(&sb).await.ok);
        let e = estado(&hub, &env_b);
        assert_eq!(e[0].1, AssignmentState::Error, "{e:?}");
        let msg = e[0].2.as_deref().unwrap();
        assert!(msg.contains("sem rede no teste"), "{e:?}");
        let destino = b.env.tmp.path().join("projetos").join("outro");
        assert!(msg.contains(&destino.display().to_string()), "{msg}");
        // Erro de novo no próximo pull: tenta outra vez, sem relato repetido.
        let c = pull(&sb).await;
        assert_eq!(c.pending_applies, 1, "{c:?}");
        assert_eq!(apply(&sb).await, 0);
        // O legado de B (demo), não atribuído a ele, saiu da lista.
        let fora = b.env.sessions.ledger().list_unassigned_projects().unwrap();
        assert_eq!(fora[0].gh_repo, "demo");
        assert!(b.env.repo.exists());
    }

    /// Um clone lento não segura o envio do outbox nem o pull seguinte.
    #[tokio::test(flavor = "multi_thread")]
    async fn sync_now_nao_espera_o_clone() {
        let hub = new_hub();
        let tok = hub.lock().add_legacy_env_token("a").unwrap();
        let url = hub_up(&hub).await;
        let a = env();
        let env_a = a.env.sessions.ledger().env_id().to_string();
        let sa = sender_with(&a, &url, &tok, "sleep 3\necho 'gh: lento' >&2\nexit 1");
        assert!(sync_now(&sa).await.error.is_none());
        hub.lock()
            .add_assignment(DEMO.0, "outro", &env_a, None)
            .unwrap();
        a.env
            .sessions
            .ledger()
            .ensure_work_item(a.env.project_id, 11, ct_core::WorkItemKind::Issue)
            .unwrap();
        let t = std::time::Instant::now();
        let r = sync_now(&sa).await;
        assert!(r.ok && r.sent > 0, "{r:?}");
        assert_eq!(r.config.as_ref().unwrap().pending_applies, 1);
        // Outro pull durante o clone também não espera.
        assert!(pull(&sa).await.ok);
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        // O clone termina (com erro) e o relato chega no envio seguinte.
        apply(&sa).await;
        assert!(sync_now(&sa).await.ok);
        let e = estado(&hub, &env_a);
        assert_eq!(e[0].1, AssignmentState::Error, "{e:?}");
        assert!(e[0].2.as_deref().unwrap().contains("gh: lento"));
    }

    /// `repos_root` mudou no ambiente, sem mudança no hub: o caminho novo é
    /// clonado/validado e relatado.
    #[tokio::test(flavor = "multi_thread")]
    async fn repos_root_novo_reaplica() {
        let hub = new_hub();
        let tok = hub.lock().add_legacy_env_token("a").unwrap();
        let url = hub_up(&hub).await;
        let a = env();
        let env_a = a.env.sessions.ledger().env_id().to_string();
        // Clones já existentes em duas raízes.
        let root = |n: &str| a.env.tmp.path().join(n);
        for r in ["raiz1", "raiz2"] {
            let d = root(r).join("outro");
            std::fs::create_dir_all(&d).unwrap();
            git_in(&d, &["init", "-q"]);
            git_in(
                &d,
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/deep-ion-ai/outro",
                ],
            );
        }
        let com_raiz = |r: &str| {
            let s = sender(&a, &url, &tok);
            let mut s = Arc::into_inner(s).unwrap();
            s.config.repos_root = root(r);
            Arc::new(s)
        };
        let s1 = com_raiz("raiz1");
        assert!(sync_now(&s1).await.error.is_none());
        hub.lock()
            .add_assignment(DEMO.0, "outro", &env_a, None)
            .unwrap();
        sync_now(&s1).await;
        apply(&s1).await;
        assert!(sync_now(&s1).await.ok);
        let rel = || {
            hub.lock()
                .list_assignments(&AssignmentFilter::default())
                .unwrap()[0]
                .clone()
        };
        assert_eq!(rel().state, AssignmentState::Applied);
        let path1 = root("raiz1").join("outro").display().to_string();
        assert_eq!(rel().reported_path.as_deref(), Some(path1.as_str()));

        // Daemon reiniciado com outra raiz: o hub responde `changed: false`.
        let s2 = com_raiz("raiz2");
        let c = pull(&s2).await;
        assert!(!c.changed, "{c:?}");
        assert_eq!((c.updated.len(), c.pending_applies), (1, 1), "{c:?}");
        assert_eq!(apply(&s2).await, 1);
        assert!(sync_now(&s2).await.ok);
        let path2 = root("raiz2").join("outro").display().to_string();
        assert_eq!(rel().reported_path.as_deref(), Some(path2.as_str()));
        assert_eq!(rel().state, AssignmentState::Applied);
    }

    /// A remoção chega por `removed` e pela ausência em `projects`; o clone
    /// fica no disco.
    #[tokio::test(flavor = "multi_thread")]
    async fn remocao_chega_e_o_clone_fica() {
        let hub = new_hub();
        let tok = hub.lock().add_legacy_env_token("a").unwrap();
        let url = hub_up(&hub).await;
        let a = env();
        let env_a = a.env.sessions.ledger().env_id().to_string();
        let sa = sender(&a, &url, &tok);
        assert!(sync_now(&sa).await.error.is_none());
        let repo_a = a.env.repo.display().to_string();
        hub.lock()
            .add_assignment(DEMO.0, DEMO.1, &env_a, Some(&repo_a))
            .unwrap();
        assert!(sync_now(&sa).await.ok);
        assert_eq!(repos(&a), vec!["demo"]);

        // Por `removed`: a atribuição removida depois do `since`.
        hub.lock()
            .remove_assignment(DEMO.0, DEMO.1, &env_a)
            .unwrap();
        let (since, epoch) = {
            let l = a.env.sessions.ledger();
            (l.hub_config_rev().unwrap(), l.hub_config_epoch().unwrap())
        };
        let cfg = hub.lock().env_config(&env_a, since, epoch).unwrap();
        assert_eq!(cfg.removed.as_ref().unwrap()[0].repo, "demo");
        let c = pull(&sa).await;
        assert_eq!(c.unassigned, vec!["deep-ion-ai/demo"], "{c:?}");
        assert!(repos(&a).is_empty());
        let fora = a.env.sessions.ledger().list_unassigned_projects().unwrap();
        assert_eq!(fora[0].id, a.env.project_id);
        assert!(a.env.repo.join(".git").exists(), "o clone fica no disco");

        // Pela ausência em `projects`: um cache com projeto que o hub não
        // manda mais (ex.: hub restaurado de snapshot).
        hub.lock()
            .add_assignment(DEMO.0, DEMO.1, &env_a, Some(&repo_a))
            .unwrap();
        pull(&sa).await;
        assert_eq!(repos(&a), vec!["demo"]);
        hub.lock()
            .conn()
            .execute("DELETE FROM assignment", [])
            .unwrap();
        hub.lock()
            .conn()
            .execute(
                "UPDATE hub_meta SET value = value + 1 WHERE key = 'config_rev'",
                [],
            )
            .unwrap();
        let c = pull(&sa).await;
        assert_eq!(c.unassigned, vec!["deep-ion-ai/demo"], "{c:?}");
        assert!(repos(&a).is_empty());
    }

    /// Hub fora do ar: o cache fica, sem limite de idade, e o erro aparece
    /// no `hub_config`.
    #[tokio::test(flavor = "multi_thread")]
    async fn hub_fora_mantem_o_cache() {
        let hub = new_hub();
        let tok = hub.lock().add_legacy_env_token("a").unwrap();
        let url = hub_up(&hub).await;
        let a = env();
        let env_a = a.env.sessions.ledger().env_id().to_string();
        let up = sender(&a, &url, &tok);
        assert!(sync_now(&up).await.error.is_none());
        let repo_a = a.env.repo.display().to_string();
        hub.lock()
            .add_assignment(DEMO.0, DEMO.1, &env_a, Some(&repo_a))
            .unwrap();
        assert!(pull(&up).await.ok);
        let rev = a.env.sessions.ledger().hub_config_rev().unwrap();

        let dead = crate::test_util::DeadHub::new();
        let down = sender(&a, &dead.url, &tok);
        for _ in 0..2 {
            let c = pull(&down).await;
            assert!(!c.ok, "{c:?}");
            assert!(
                c.error.as_deref().unwrap().contains("hub inacessível"),
                "{c:?}"
            );
        }
        assert_eq!(repos(&a), vec!["demo"]);
        assert_eq!(a.env.sessions.ledger().hub_config_rev().unwrap(), rev);
        let st = status(Some(&down), &a.env.sessions.ledger(), None);
        assert_eq!(st.failures, 2);
        assert!(st.last_error.unwrap().contains("hub inacessível"));
        assert_eq!(st.config_rev, rev);
        assert_eq!(down.next_pull_delay(), Duration::from_secs(240));
        let r = sync_now(&down).await;
        assert!(!r.ok && r.config.unwrap().error.is_some());
    }

    /// Hub antigo (sem `/sync/config`): `404` não é erro, e os projetos
    /// locais legados continuam valendo.
    #[tokio::test(flavor = "multi_thread")]
    async fn hub_antigo_404_mantem_os_legados() {
        let app = axum::Router::new().route(
            "/sync/push",
            axum::routing::post(|| async { axum::Json(serde_json::json!({ "last_seq": 0 })) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let a = env();
        let s = sender(&a, &url, "t");
        let c = pull(&s).await;
        assert!(c.ok && c.legacy_hub && c.error.is_none(), "{c:?}");
        assert_eq!(repos(&a), vec!["demo"]);
        let p = a
            .env
            .sessions
            .ledger()
            .get_project(a.env.project_id)
            .unwrap();
        assert_eq!((p.config_rev, p.unassigned_at), (None, None));
        assert_eq!(a.env.sessions.ledger().hub_config_rev().unwrap(), None);
        let st = status(Some(&s), &a.env.sessions.ledger(), None);
        assert!(st.legacy_hub && st.last_error.is_none() && st.failures == 0);
        let r = sync_now(&s).await;
        assert!(r.config.unwrap().legacy_hub);
    }

    #[test]
    fn caminho_padrao_e_repos_root() {
        let p = ConfigProject {
            docs: Default::default(),
            session_templates: Default::default(),
            autonomy: Default::default(),
            autonomy_runner: false,
            approval: Default::default(),
            release: Default::default(),
            previous: Vec::new(),
            owner: "o".into(),
            repo: "r".into(),
            name: "r".into(),
            base_branch: "develop".into(),
            protected_branches: vec![],
            repo_path: String::new(),
            rev: 1,
            tracker: Default::default(),
            forge: Default::default(),
            branch_pattern: None,
            attribution: true,
            sync: false,
            rules: Default::default(),
        };
        assert_eq!(resolve_repo_path(Path::new("/src"), &p), "/src/r");
        let abs = ConfigProject {
            repo_path: "/x/r".into(),
            ..p.clone()
        };
        assert_eq!(resolve_repo_path(Path::new("/src"), &abs), "/x/r");
        let home = ConfigProject {
            repo_path: "~/r".into(),
            ..p
        };
        assert!(!resolve_repo_path(Path::new("/src"), &home).starts_with('~'));
    }
}

#[cfg(test)]
mod credenciais_tests {
    use super::*;
    use serde_json::json;

    fn cfg_com_jira() -> ConfigResponse {
        serde_json::from_value(json!({
            "config_rev": 7,
            "changed": true,
            "projects": [{
                "owner": "acme", "repo": "acme-web", "name": "Acme Web",
                "base_branch": "main", "protected_branches": ["main"],
                "repo_path": "", "rev": 7,
                "tracker": { "kind": "jira", "project_key": "ACME",
                             "jql": "labels = acme-web", "connection": 1 }
            }],
            "connections": [
                { "id": 1, "name": "jira-acme", "kind": "jira",
                  "endpoint": "https://jira.example.com",
                  "credential": { "kind": "command", "cmd": "pass show hub" },
                  "options": {}, "created_at": 0, "updated_at": 0 }
            ]
        }))
        .unwrap()
    }

    /// O comando do Jira que o ambiente usa com as conexões do pull e as
    /// sobrescritas `o` (#277: o runtime lê a conexão).
    fn jira_cmd(
        cfg: &ConfigResponse,
        shared: &ct_core::SharedCredentials,
        o: ct_core::ConnectionOverrides,
    ) -> String {
        shared.set_connections(cfg.connections.clone().unwrap(), o);
        let p = &cfg.projects.as_ref().unwrap()[0];
        let (r, _) = shared.resolve(&p.owner, &p.repo, &p.tracker, &p.forge);
        ct_core::provider::source_cmd(&r.tracker.unwrap().credential).unwrap()
    }

    /// #267: o `[credentials]` convertido sai também da memória. Antes, o
    /// `SharedCredentials` carregado no início do `ctowerd` continuava
    /// trocando o comando da conexão pelo antigo, por projeto.
    #[test]
    fn conversao_troca_as_credenciais_em_memoria() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("config.toml");
        std::fs::write(
            &path,
            "[credentials.\"acme/acme-web\"]\ntracker_cmd = \"pass show a\"\n",
        )
        .unwrap();
        // Como o `ctowerd` carrega no início.
        let inicial: ct_core::CredentialOverrides =
            toml::from_str::<toml::Table>(&std::fs::read_to_string(&path).unwrap())
                .unwrap()
                .remove("credentials")
                .unwrap()
                .try_into()
                .unwrap();
        let shared = ct_core::SharedCredentials::new(inicial);

        let cfg = cfg_com_jira();
        let o = apply_connections(&cfg, Some(&path), Some(&shared));
        assert_eq!(jira_cmd(&cfg, &shared, o), "pass show a");
        assert!(shared.snapshot().is_empty(), "{:?}", shared.snapshot());

        // O usuário edita a conexão; o pull seguinte usa o novo, sem a
        // credencial antiga por cima.
        std::fs::write(
            &path,
            "[connections.jira-acme]\ncredential_cmd = \"pass show b\"\n",
        )
        .unwrap();
        let cfg = cfg_com_jira();
        let o = apply_connections(&cfg, Some(&path), Some(&shared));
        assert_eq!(jira_cmd(&cfg, &shared, o), "pass show b");
    }

    /// #276: o `github.token` do ambiente vira a sobrescrita da conexão
    /// GitHub que os projetos atribuídos usam (a padrão, aqui), e não a de
    /// uma conexão GitHub sem projeto neste ambiente.
    #[test]
    fn github_token_migra_para_a_conexao_dos_projetos() {
        let d = tempfile::tempdir().unwrap();
        let dirs = ct_sessions::Dirs {
            config: d.path().join("config"),
            data: d.path().join("data"),
        };
        std::fs::create_dir_all(&dirs.config).unwrap();
        let path = dirs.config.join("config.toml");
        let l = Ledger::open_in_memory().unwrap();
        let cfg: ConfigResponse = serde_json::from_value(json!({
            "config_rev": 3,
            "changed": true,
            "projects": [{
                "owner": "acme", "repo": "acme-web", "name": "acme-web",
                "base_branch": "main", "protected_branches": [],
                "repo_path": "/x", "rev": 3
            }],
            "connections": [
                { "id": 1, "name": "github", "kind": "github", "endpoint": "",
                  "credential": { "kind": "file", "path": "~/.config/cthub/github.token" },
                  "options": {}, "created_at": 0, "updated_at": 0 },
                { "id": 2, "name": "github-acme", "kind": "github", "endpoint": "",
                  "credential": { "kind": "cli" },
                  "options": {}, "created_at": 0, "updated_at": 0 }
            ],
            "connection_names": ["github", "github-acme"]
        }))
        .unwrap();
        l.apply_hub_config(&cfg, |p| p.repo_path.clone()).unwrap();
        assert_eq!(migrate_github_token(&l, &path, &dirs), None, "sem token");

        std::fs::write(dirs.github_token_file(), "ghp_ficticio_123\n").unwrap();
        let o = migrate_github_token(&l, &path, &dirs).unwrap();
        assert!(o.credential_cmd("github").is_some(), "{o:?}");
        assert_eq!(o.credential_cmd("github-acme"), None);
        assert!(!dirs.github_token_file().exists());
        assert!(dirs.github_env_token_file().exists());
        assert_eq!(crate::env_config::read_connection_overrides(&path), o);
        assert_eq!(migrate_github_token(&l, &path, &dirs), None);
    }
}
