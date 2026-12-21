//! O laço do agendador do piloto automático (#183) no processo do hub:
//! monta a fotografia ([`snapshot`]), decide ([`super::plan::decide`]) e
//! executa as ações pelo canal reverso ([`EnvPort`]), gravando os eventos.
//! Roda a cada minuto e a cada leitura nova do plano ([`Scheduler::kick`]),
//! sem depender da UI aberta.
//!
//! No fechamento autônomo (#184), o ciclo pergunta o protocolo
//! (`env.info`) dos ambientes com sessão ociosa e PR na branch de
//! integração, manda os pedidos por `session.continue` com `text`, guarda o
//! que enviou (`autopilot_close`) e, ao bloquear, encerra a sessão e põe a
//! issue em `bloqueado` pelo mesmo caminho da mudança manual de status
//! (`status_set_manual` com o `hub_id`).
//!
//! Na análise de dependências (#215), o ciclo pergunta o protocolo aos
//! ambientes dos projetos autônomos, inicia a sessão de análise pelo
//! `session.start_project` (`analysis: true`, com o prompt renderizado
//! aqui), acorda-a pelo `session.continue` e a encerra no fim da janela,
//! guardando a rodada (`autopilot_analysis`).

use super::plan::{
    self, Action, AnalysisStart, Outcome, ProjectPlan, ResumeVia, SendKind, Snapshot,
};
use crate::HubState;
use ct_core::{AutonomyState, PrState, SessionState, WorkItemStatus};
use ct_http::rpc::{invalid, str_param, RpcResult};
use ct_hub_store::{
    AutonomyWip, AutopilotEvent, AutopilotSession, AutopilotSettings, Hub, ParkedSession,
    RankingFilter, SharedHub, RANKING_MAX,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

/// Intervalo do ciclo.
pub const TICK: Duration = Duration::from_secs(60);
/// Espera depois de subir o hub antes do primeiro ciclo: os ambientes
/// reabrem o canal.
const FIRST_TICK: Duration = Duration::from_secs(20);
/// Um início que o ambiente ainda não sincronizou conta como sessão viva
/// por este tempo.
const PENDING_START_MS: i64 = 10 * 60_000;

/// Uma sessão que o agendador encerrou e o ambiente ainda não
/// sincronizou não é encerrada de novo por este tempo.
const PENDING_END_MS: i64 = 10 * 60_000;

/// Texto do `session.resume` da sessão estacionada que encerrou.
/// O mesmo texto do `session.continue` do ambiente
/// (`ct_sessions::remote::CONTINUE_TEXT`).
const RESUME_PROMPT: &str =
    "O limite do plano renovou. Continue a issue de onde parou, sem perguntar.";

/// Estado do laço no `HubState`.
#[derive(Debug, Default)]
pub struct Scheduler {
    kick: Notify,
    last_tick_at: AtomicI64,
    /// Protocolo de cada ambiente lido no último ciclo (`env.info`), para o
    /// `status` do painel saber se o ambiente roda a análise (#215).
    protocols: std::sync::Mutex<Protocols>,
}

/// Protocolo `(major, minor)` de cada ambiente, por id.
pub type Protocols = std::collections::BTreeMap<String, (u32, u32)>;

impl Scheduler {
    /// Pede um ciclo já (leitura nova do plano, pausa retomada).
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    /// Último ciclo (ms); `None` = ainda não rodou.
    pub fn last_tick_at(&self) -> Option<i64> {
        Some(self.last_tick_at.load(Ordering::Relaxed)).filter(|t| *t > 0)
    }

    /// Os protocolos lidos no último ciclo.
    pub fn protocols(&self) -> Protocols {
        self.protocols
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// O que o agendador usa do canal reverso: dá para trocar nos testes.
pub trait EnvPort: Send + Sync {
    fn online(&self, env_id: &str) -> bool;
    fn call(
        &self,
        env_id: String,
        method: &'static str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = RpcResult> + Send + '_>>;
}

/// O canal de verdade, pelo `call_env` do `/ws` (limite de trabalho em
/// andamento e modelo da issue aplicados lá).
pub(crate) struct HubPort(pub(crate) HubState);

impl EnvPort for HubPort {
    fn online(&self, env_id: &str) -> bool {
        self.0.channels.is_online(env_id)
    }

    fn call(
        &self,
        env_id: String,
        method: &'static str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = RpcResult> + Send + '_>> {
        Box::pin(crate::ws::call_env(&self.0, env_id, method, params))
    }
}

/// Sobe o laço em segundo plano.
pub fn spawn(st: HubState) {
    tokio::spawn(async move {
        let port = HubPort(st.clone());
        tokio::time::sleep(FIRST_TICK).await;
        loop {
            let now = ct_core::now_ms();
            let mut protocols = st.autopilot.protocols();
            match tick_with(&st.hub, &port, &st.hub_id, now, &mut protocols).await {
                Ok(n) if n > 0 => st.autopilot_changed(),
                Ok(_) => {}
                Err(e) => tracing::warn!("piloto automático: ciclo falhou: {e}"),
            }
            *st.autopilot
                .protocols
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = protocols;
            // Resumo da manhã (#185): no horário da política, uma vez por
            // dia útil; vira o card da Visão geral e a Web Push.
            let hub = st.hub.clone();
            match tokio::task::spawn_blocking(move || super::digest::run(&hub.lock(), now)).await {
                Ok(Ok(Some(d))) => {
                    tracing::info!(
                        "piloto automático: resumo da manhã gerado ({} projetos)",
                        d.projects.len()
                    );
                    st.autopilot_changed();
                    st.push_kick();
                }
                Ok(Ok(None)) => {}
                Ok(Err(e)) => tracing::warn!("piloto automático: resumo da manhã falhou: {e}"),
                Err(e) => tracing::warn!("piloto automático: resumo da manhã falhou: {e}"),
            }
            st.autopilot.last_tick_at.store(now, Ordering::Relaxed);
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = st.autopilot.kick.notified() => {
                    // Junta avisos seguidos (vários pushes com plano).
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    });
}

/// `reason` do evento `started` da sessão sonda (conta sem leitura do
/// plano, veja [`plan`]).
pub const PROBE_REASON: &str = "sem_leitura_sonda";

fn ledger_err(e: ct_ledger::LedgerError) -> String {
    e.to_string()
}

/// Fotografia do hub em `now`.
pub fn snapshot(hub: &Hub, port: &dyn EnvPort, now: i64) -> ct_ledger::Result<Snapshot> {
    let mut s = Snapshot {
        now,
        settings: hub.autopilot_settings()?,
        ..Default::default()
    };
    let accounts: std::collections::BTreeMap<String, String> = hub
        .list_env_plans()?
        .into_iter()
        .filter_map(|(env, _, r)| r.account.map(|a| (env, a.key)))
        .collect();
    for e in hub.list_envs()? {
        s.envs.insert(
            e.env_id.clone(),
            plan::EnvSnap {
                online: port.online(&e.env_id),
                autonomous: e.autonomous,
                account: accounts.get(&e.env_id).cloned(),
                name: e.name,
                continue_text: None,
                analysis: None,
            },
        );
    }
    let keys: std::collections::BTreeSet<&String> = accounts.values().collect();
    for key in keys {
        let view = super::account_plan(hub, key, now)?;
        let decision = hub
            .autopilot_policy(key)?
            .map(|p| ct_core::plan::budget::evaluate(&p, &view, now));
        s.accounts.insert(
            key.clone(),
            plan::AccountSnap {
                decision,
                exhausted: plan::exhausted(&view),
            },
        );
    }
    s.sessions = hub.autopilot_sessions()?;
    for (i, (env_id, owner, repo, n)) in hub
        .autopilot_pending_starts(now - PENDING_START_MS)?
        .into_iter()
        .enumerate()
    {
        s.sessions.push(AutopilotSession {
            session_id: format!("pendente-{i}"),
            env_id,
            state: SessionState::Starting,
            owner,
            repo,
            gh_number: n,
            started_at: now,
        });
    }
    s.parked = hub.list_parked()?;
    s.idle = hub
        .autopilot_idle_sessions()?
        .into_iter()
        .map(|i| (i.session_id.clone(), i))
        .collect();
    s.ended = hub
        .autopilot_recent_ends(now - PENDING_END_MS)?
        .into_iter()
        .collect();
    s.waiting = hub
        .autopilot_waiting_sessions()?
        .into_iter()
        .map(|w| (w.session_id.clone(), w))
        .collect();
    let projects = hub.list_projects()?;
    // Fechamento autônomo (#184): o PR aberto da issue contra a branch de
    // integração, de cada sessão autônoma ociosa.
    let closes: std::collections::BTreeMap<i64, ct_hub_store::CloseState> = hub
        .autopilot_close_states()?
        .into_iter()
        .map(|c| (c.work_item_id, c))
        .collect();
    for i in s.idle.values().filter(|i| i.autonomous) {
        let Some(x) = s.sessions.iter().find(|x| x.session_id == i.session_id) else {
            continue;
        };
        let Some(p) = projects.iter().find(|p| {
            p.autonomy.is_on()
                && p.gh_owner.eq_ignore_ascii_case(&x.owner)
                && p.gh_repo.eq_ignore_ascii_case(&x.repo)
        }) else {
            continue;
        };
        let integration = p.autonomy.branch().to_string();
        let Some(pr) = hub
            .prs_for_work_item(i.work_item_id)?
            .into_iter()
            .find(|pr| pr.state == PrState::Open && pr.base == integration)
        else {
            continue;
        };
        s.closing.insert(
            i.session_id.clone(),
            plan::Closing {
                work_item_id: i.work_item_id,
                checks: hub.pr_checks(p.id, pr.number)?,
                feedback: hub.pr_feedback(p.id, pr.number)?,
                state: closes.get(&i.work_item_id).cloned().unwrap_or_default(),
                integration,
                pr,
            },
        );
    }
    for p in projects {
        if !p.autonomy.is_on() {
            continue;
        }
        let Some(env_id) = p.autonomy.env_id.clone() else {
            continue;
        };
        let conflict = p
            .autonomy_report
            .as_ref()
            .filter(|r| r.state == AutonomyState::Conflict)
            .map(|r| {
                r.message
                    .clone()
                    .unwrap_or_else(|| format!("{} em conflito com a base", r.branch))
            });
        let autonomy_error = p
            .autonomy_report
            .as_ref()
            .filter(|r| r.state == AutonomyState::Error)
            .map(|r| {
                r.message
                    .clone()
                    .unwrap_or_else(|| format!("erro em {}", r.branch))
            });
        let filter = RankingFilter {
            project: Some((p.gh_owner.clone(), p.gh_repo.clone())),
            priority: None,
        };
        let meta = hub.autopilot_issue_meta(p.id)?;
        // Sub-issues de épico em execução (#303): o motor do épico as dirige.
        let epic_run = hub.epic_run_numbers(p.id)?;
        let mut items = Vec::new();
        for r in hub.ranking(&filter, RANKING_MAX)?.items {
            let model = hub
                .issue_agent(&p.gh_owner, &p.gh_repo, r.number)?
                .and_then(|a| a.model);
            let (updated_at, labels) = meta.get(&r.number).cloned().unwrap_or_default();
            let fingerprint = ct_hub_store::issue_fingerprint(
                r.title.as_deref().unwrap_or_default(),
                updated_at,
                r.priority.map(|p| p.as_str()),
                &labels,
            );
            items.push(plan::ItemSnap {
                number: r.number,
                title: r.title,
                kind: r.kind,
                status: r.status,
                priority: r.priority,
                model,
                approved: hub.is_approved(&p.gh_owner, &p.gh_repo, r.number)?,
                fingerprint,
                epic_run: epic_run.contains(&r.number),
            });
        }
        // Dependências (#215): as arestas e a situação de cada bloqueante
        // citado nas ativas.
        let integration = p.autonomy.branch().to_string();
        let deps = hub.autopilot_dependencies(p.id)?;
        let cited: std::collections::BTreeSet<i64> = deps
            .iter()
            .filter(|d| !d.removed)
            .map(|d| d.blocker)
            .collect();
        let tracker_hint = match &p.tracker {
            ct_core::TrackerConfig::Github(_) => {
                format!("`gh issue view <número> -R {}/{}`", p.gh_owner, p.gh_repo)
            }
            ct_core::TrackerConfig::Jira(_) => "`jira issue view <chave>`".to_string(),
            ct_core::TrackerConfig::Gitlab(_) => format!(
                "`glab issue view <número> -R {}`",
                p.tracker_ref().gitlab_path().unwrap_or_default()
            ),
        };
        s.projects.push(plan::ProjectSnap {
            wip: hub.project_wip(p.id)?,
            approval_label: p.approval.active_label().map(String::from),
            blockers: hub.autopilot_blocker_states(p.id, &integration, &cited)?,
            order: hub.autopilot_order(p.id)?,
            analysed: hub.autopilot_analysed(p.id)?,
            project_id: p.id,
            templates: p.session_templates.clone(),
            owner: p.gh_owner,
            repo: p.gh_repo,
            env_id,
            conflict,
            autonomy_error,
            items,
            integration,
            deps,
            tracker_hint,
        });
    }
    // Rodadas de análise abertas (#215) e o estado das sessões delas.
    let rounds = hub.autopilot_analyses()?;
    let names: std::collections::BTreeMap<i64, (String, String)> = if rounds.is_empty() {
        Default::default()
    } else {
        hub.list_projects()?
            .into_iter()
            .map(|p| (p.id, (p.gh_owner, p.gh_repo)))
            .collect()
    };
    for r in rounds {
        if let Some(sid) = &r.session_id {
            if let Some(st) = hub.autopilot_session_state(sid)? {
                s.analysis_states.insert(sid.clone(), st);
            }
        }
        // Projeto apagado: sem nome, e o `decide` fecha a rodada.
        let (owner, repo) = names
            .get(&r.project_id)
            .cloned()
            .unwrap_or_else(|| ("projeto".into(), r.project_id.to_string()));
        s.analyses.insert(
            r.project_id,
            plan::AnalysisSnap {
                owner,
                repo,
                round: r,
            },
        );
    }
    Ok(s)
}

fn event(kind: &str, scope: String, message: String, at: i64) -> AutopilotEvent {
    AutopilotEvent {
        at,
        kind: kind.into(),
        scope,
        message,
        ..Default::default()
    }
}

fn parked_event(kind: &str, p: &ParkedSession, message: String, at: i64) -> AutopilotEvent {
    AutopilotEvent {
        account_key: Some(p.account_key.clone()),
        env_id: Some(p.env_id.clone()),
        owner: Some(p.owner.clone()),
        repo: Some(p.repo.clone()),
        gh_number: Some(p.gh_number),
        session_id: Some(p.session_id.clone()),
        reason: Some(p.window.clone()),
        ..event(
            kind,
            format!("item:{}/{}#{}", p.owner, p.repo, p.gh_number),
            message,
            at,
        )
    }
}

/// Código estável da falha de início, pelo erro do ambiente ou do hub.
fn start_error_reason(code: i64) -> &'static str {
    match code {
        c if c == ct_http::sync::AUTONOMY_CONFLICT => "conflict",
        c if c == crate::wip::WIP_LIMIT_REACHED => "wip_limit",
        c if c == ct_http::sync::APPROVAL_REQUIRED => "approval_required",
        c if c == ct_http::sync::CHANNEL_ENV_OFFLINE => "env_offline",
        c if c == ct_http::sync::CHANNEL_TIMEOUT => "timeout",
        -32602 => "invalid_params",
        _ => "env_error",
    }
}

/// O que o ambiente aceita, pelo protocolo; `None` = não se sabe.
fn set_protocol(e: &mut plan::EnvSnap, protocol: Option<(u32, u32)>) {
    e.continue_text = protocol.map(|p| p >= plan::CONTINUE_TEXT_PROTOCOL);
    e.analysis = protocol.map(|p| p >= plan::ANALYSIS_PROTOCOL);
}

/// O protocolo do ambiente, pelo `env.info`; `None` = não respondeu agora.
/// Sem o campo (ou ilegível) conta como `0.0`: anterior a tudo.
pub(crate) async fn env_protocol(port: &dyn EnvPort, env_id: &str) -> Option<(u32, u32)> {
    let v = port
        .call(env_id.to_string(), "env.info", json!({}))
        .await
        .ok()?;
    Some(info_protocol(&v))
}

/// O protocolo na resposta do `env.info`; sem o campo (ou ilegível) conta
/// como `0.0`: anterior a tudo.
pub(crate) fn info_protocol(info: &Value) -> (u32, u32) {
    info.get("protocol")
        .and_then(Value::as_str)
        .and_then(plan::parse_protocol)
        .unwrap_or((0, 0))
}

/// Executa um ciclo; devolve quantos eventos gravou. `hub_id` = a
/// identidade do hub nos eventos de status que ele grava (o bloqueio,
/// #184).
pub async fn tick(
    hub: &SharedHub,
    port: &dyn EnvPort,
    hub_id: &str,
    now: i64,
) -> Result<usize, String> {
    tick_with(hub, port, hub_id, now, &mut Protocols::new()).await
}

/// [`tick`] guardando em `protocols` a versão de cada ambiente que
/// respondeu ao `env.info` (o `status` do painel a reaproveita).
pub async fn tick_with(
    hub: &SharedHub,
    port: &dyn EnvPort,
    hub_id: &str,
    now: i64,
    protocols: &mut Protocols,
) -> Result<usize, String> {
    let mut snap = {
        let h = hub.lock();
        snapshot(&h, port, now).map_err(ledger_err)?
    };
    // Só pergunta a versão aos ambientes com algo a fechar e aos dos
    // projetos autônomos (a análise de dependências, #215).
    let envs: std::collections::BTreeSet<String> = snap
        .sessions
        .iter()
        .filter(|x| snap.closing.contains_key(&x.session_id))
        .map(|x| x.env_id.clone())
        .chain(snap.projects.iter().map(|p| p.env_id.clone()))
        .filter(|id| snap.envs.get(id).is_some_and(|e| e.online))
        .collect();
    for id in envs {
        let protocol = env_protocol(port, &id).await;
        if let Some(p) = protocol {
            protocols.insert(id.clone(), p);
        }
        if let Some(e) = snap.envs.get_mut(&id) {
            set_protocol(e, protocol);
        }
    }
    let outcome = plan::decide(&snap);
    let mut events: Vec<AutopilotEvent> = outcome
        .refusals
        .iter()
        .map(|r| AutopilotEvent {
            reason: Some(r.reason.clone()),
            account_key: r.account.clone(),
            env_id: r.env_id.clone(),
            owner: r.owner.clone(),
            repo: r.repo.clone(),
            ..event("refused", r.scope.clone(), r.message.clone(), now)
        })
        .collect();
    events.extend(outcome.notices.iter().map(|(kind, r)| AutopilotEvent {
        reason: Some(r.reason.clone()),
        account_key: r.account.clone(),
        env_id: r.env_id.clone(),
        owner: r.owner.clone(),
        repo: r.repo.clone(),
        ..event(kind, r.scope.clone(), r.message.clone(), now)
    }));
    for a in outcome.actions {
        match a {
            Action::Park(p) => {
                hub.lock().park_session(&p).map_err(ledger_err)?;
                let m = format!(
                    "{}/{}#{}: limite do plano atingido ({}); a sessão fica estacionada e é \
                     retomada depois do reset",
                    p.owner,
                    p.repo,
                    p.gh_number,
                    window_label(&p.window)
                );
                events.push(parked_event("parked", &p, m, now));
            }
            Action::Unpark { parked, message } => {
                hub.lock()
                    .unpark_session(&parked.session_id)
                    .map_err(ledger_err)?;
                events.push(parked_event("unparked", &parked, message, now));
            }
            Action::Resume { parked, via } => {
                let (method, params) = match via {
                    ResumeVia::Continue => (
                        "session.continue",
                        json!({ "session_id": parked.session_id }),
                    ),
                    ResumeVia::Resume => (
                        "session.resume",
                        json!({ "session_id": parked.session_id, "prompt": RESUME_PROMPT }),
                    ),
                };
                let slug = format!("{}/{}#{}", parked.owner, parked.repo, parked.gh_number);
                match port.call(parked.env_id.clone(), method, params).await {
                    Ok(_) => {
                        hub.lock()
                            .unpark_session(&parked.session_id)
                            .map_err(ledger_err)?;
                        events.push(parked_event(
                            "resumed",
                            &parked,
                            format!("{slug}: sessão retomada depois do reset do plano"),
                            now,
                        ));
                    }
                    // Canal caiu entre a fotografia e a chamada: tenta no
                    // próximo ciclo.
                    Err((c, _))
                        if c == ct_http::sync::CHANNEL_ENV_OFFLINE
                            || c == ct_http::sync::CHANNEL_TIMEOUT => {}
                    Err((_, m)) => {
                        hub.lock()
                            .unpark_session(&parked.session_id)
                            .map_err(ledger_err)?;
                        events.push(parked_event(
                            "resume_failed",
                            &parked,
                            format!("{slug}: a retomada falhou ({method}): {m}"),
                            now,
                        ));
                    }
                }
            }
            Action::End {
                session: x,
                reason,
                message,
            } => {
                let slug = format!("{}/{}#{}", x.owner, x.repo, x.gh_number);
                let ev = |kind: &str, reason: &str, message: String| AutopilotEvent {
                    env_id: Some(x.env_id.clone()),
                    owner: Some(x.owner.clone()),
                    repo: Some(x.repo.clone()),
                    gh_number: Some(x.gh_number),
                    session_id: Some(x.session_id.clone()),
                    reason: Some(reason.into()),
                    ..event(kind, format!("item:{slug}"), message, now)
                };
                match port
                    .call(
                        x.env_id.clone(),
                        "session.kill",
                        json!({ "session_id": x.session_id }),
                    )
                    .await
                {
                    Ok(_) => events.push(ev("ended", reason, message)),
                    // Canal caiu entre a fotografia e a chamada: tenta no
                    // próximo ciclo.
                    Err((c, _))
                        if c == ct_http::sync::CHANNEL_ENV_OFFLINE
                            || c == ct_http::sync::CHANNEL_TIMEOUT => {}
                    Err((_, m)) => events.push(ev(
                        "end_failed",
                        reason,
                        format!("{slug}: o encerramento da sessão ociosa falhou: {m}"),
                    )),
                }
            }
            Action::Track(c) => {
                hub.lock()
                    .save_autopilot_close(&c, now)
                    .map_err(ledger_err)?;
            }
            Action::Send {
                session: x,
                kind,
                close,
                text,
                message,
            } => {
                let slug = format!("{}/{}#{}", x.owner, x.repo, x.gh_number);
                let (ev_kind, reason) = match kind {
                    SendKind::Feedback(r) => ("feedback_sent", r),
                    SendKind::Merge => ("merge_requested", plan::MERGE_GREEN),
                };
                let ev = |kind: &str, message: String| AutopilotEvent {
                    env_id: Some(x.env_id.clone()),
                    owner: Some(x.owner.clone()),
                    repo: Some(x.repo.clone()),
                    gh_number: Some(x.gh_number),
                    session_id: Some(x.session_id.clone()),
                    reason: Some(reason.into()),
                    ..event(kind, format!("item:{slug}"), message, now)
                };
                match port
                    .call(
                        x.env_id.clone(),
                        "session.continue",
                        json!({ "session_id": x.session_id, "text": text }),
                    )
                    .await
                {
                    Ok(_) => {
                        hub.lock()
                            .save_autopilot_close(&close, now)
                            .map_err(ledger_err)?;
                        events.push(ev(ev_kind, message));
                    }
                    Err((c, _))
                        if c == ct_http::sync::CHANNEL_ENV_OFFLINE
                            || c == ct_http::sync::CHANNEL_TIMEOUT => {}
                    Err((_, m)) => events.push(ev(
                        "continue_failed",
                        format!("{slug}: o envio ao agente falhou (session.continue): {m}"),
                    )),
                }
            }
            Action::Block {
                session: x,
                work_item_id,
                reason,
                status_reason,
                message,
            } => {
                let slug = format!("{}/{}#{}", x.owner, x.repo, x.gh_number);
                let killed = port
                    .call(
                        x.env_id.clone(),
                        "session.kill",
                        json!({ "session_id": x.session_id }),
                    )
                    .await;
                let message = match killed {
                    // Canal caiu: tenta no próximo ciclo.
                    Err((c, _))
                        if c == ct_http::sync::CHANNEL_ENV_OFFLINE
                            || c == ct_http::sync::CHANNEL_TIMEOUT =>
                    {
                        continue;
                    }
                    Ok(_) => message,
                    // A sessão já não roda no ambiente: bloqueia mesmo assim.
                    Err((_, m)) => format!("{message} (o encerramento falhou: {m})"),
                };
                {
                    let h = hub.lock();
                    h.set_status_manual(
                        &x.owner,
                        &x.repo,
                        x.gh_number,
                        WorkItemStatus::Bloqueado,
                        Some(&status_reason),
                        hub_id,
                    )
                    .map_err(ledger_err)?;
                    h.clear_autopilot_close(work_item_id).map_err(ledger_err)?;
                }
                events.push(AutopilotEvent {
                    env_id: Some(x.env_id.clone()),
                    owner: Some(x.owner.clone()),
                    repo: Some(x.repo.clone()),
                    gh_number: Some(x.gh_number),
                    session_id: Some(x.session_id.clone()),
                    reason: Some(reason.into()),
                    ..event("blocked", format!("item:{slug}"), message, now)
                });
            }
            Action::StartAnalysis(a) => {
                events.extend(start_analysis(hub, port, a, now).await?);
            }
            Action::ContinueAnalysis {
                round,
                owner,
                repo,
                text,
                message,
            } => {
                let Some(sid) = round.session_id.clone() else {
                    continue;
                };
                let ev = analysis_event(&owner, &repo, &round.env_id, Some(&sid), now);
                match port
                    .call(
                        round.env_id.clone(),
                        "session.continue",
                        json!({ "session_id": sid, "text": text }),
                    )
                    .await
                {
                    Ok(_) => {
                        hub.lock()
                            .save_autopilot_analysis(&round)
                            .map_err(ledger_err)?;
                        events.push(AutopilotEvent {
                            kind: plan::EV_ANALYSIS_STARTED.into(),
                            reason: Some(plan::ANALYSIS_REANALYSIS.into()),
                            message,
                            ..ev
                        });
                    }
                    Err((c, _))
                        if c == ct_http::sync::CHANNEL_ENV_OFFLINE
                            || c == ct_http::sync::CHANNEL_TIMEOUT => {}
                    // A sessão não aceitou: falha, e outra inicia depois.
                    Err((_, m)) => {
                        let failed = ct_hub_store::AnalysisRound {
                            session_id: None,
                            pending: Default::default(),
                            failed_at: Some(now),
                            ..round
                        };
                        hub.lock()
                            .save_autopilot_analysis(&failed)
                            .map_err(ledger_err)?;
                        events.push(AutopilotEvent {
                            kind: plan::EV_ANALYSIS_FAILED.into(),
                            reason: Some("continue_failed".into()),
                            message: format!(
                                "{owner}/{repo}: o pedido de reanálise falhou (session.continue): {m}"
                            ),
                            ..ev
                        });
                    }
                }
            }
            Action::CloseAnalysis {
                round,
                owner,
                repo,
                message,
            } => {
                if let Some(sid) = &round.session_id {
                    // Ambiente offline ou sessão já encerrada: a rodada fecha
                    // mesmo assim.
                    let _ = port
                        .call(
                            round.env_id.clone(),
                            "session.kill",
                            json!({ "session_id": sid }),
                        )
                        .await;
                }
                hub.lock()
                    .close_autopilot_analysis(round.project_id)
                    .map_err(ledger_err)?;
                events.push(AutopilotEvent {
                    kind: plan::EV_ANALYSIS_ENDED.into(),
                    reason: Some("fim_da_janela".into()),
                    message,
                    ..analysis_event(
                        &owner,
                        &repo,
                        &round.env_id,
                        round.session_id.as_deref(),
                        now,
                    )
                });
            }
            Action::FailAnalysis {
                round,
                kill,
                owner,
                repo,
                message,
            } => {
                if let Some(sid) = &kill {
                    let _ = port
                        .call(
                            round.env_id.clone(),
                            "session.kill",
                            json!({ "session_id": sid }),
                        )
                        .await;
                }
                hub.lock()
                    .save_autopilot_analysis(&round)
                    .map_err(ledger_err)?;
                events.push(AutopilotEvent {
                    kind: plan::EV_ANALYSIS_FAILED.into(),
                    reason: Some(
                        if kill.is_some() {
                            "parada"
                        } else {
                            "sessao_encerrada"
                        }
                        .into(),
                    ),
                    message,
                    ..analysis_event(&owner, &repo, &round.env_id, kill.as_deref(), now)
                });
            }
            Action::Start(i) => {
                let slug = format!("{}/{}#{}", i.owner, i.repo, i.number);
                // Sem `prompt` (o ambiente monta o autônomo, #191) e nunca
                // com `override_approval` (#124); o modelo e o esforço da
                // issue entram no `call_env` (#182). O `title` sai do espelho
                // do hub: logo depois da atribuição, o do ambiente ainda não
                // tem a issue, e sem ele o `session.start` é recusado.
                let params = json!({
                    "owner": i.owner,
                    "repo": i.repo,
                    "gh_number": i.number,
                    "title": i.title,
                    "autonomous": true,
                });
                let base = AutopilotEvent {
                    account_key: Some(i.account.clone()),
                    env_id: Some(i.env_id.clone()),
                    owner: Some(i.owner.clone()),
                    repo: Some(i.repo.clone()),
                    gh_number: Some(i.number),
                    ..Default::default()
                };
                match port.call(i.env_id.clone(), "session.start", params).await {
                    Ok(v) => {
                        let sid = v.get("id").and_then(Value::as_str).map(String::from);
                        // A sonda sem leitura do plano fica distinguível no
                        // histórico: `reason` = `sem_leitura_sonda`.
                        let (reason, extra) = if i.probe {
                            (
                                Some(PROBE_REASON.to_string()),
                                " (sonda: a conta não tem leitura do plano; esta sessão traz a \
                                 primeira)",
                            )
                        } else {
                            (None, "")
                        };
                        events.push(AutopilotEvent {
                            session_id: sid,
                            reason,
                            ..event(
                                "started",
                                format!("project:{}/{}", i.owner, i.repo),
                                format!("{slug}: sessão autônoma iniciada com {}{extra}", i.model),
                                now,
                            )
                            .merge(&base)
                        });
                    }
                    Err((code, m)) => {
                        events.push(AutopilotEvent {
                            reason: Some(start_error_reason(code).into()),
                            ..event(
                                "start_failed",
                                format!("item:{slug}"),
                                format!("{slug}: o início foi recusado: {m}"),
                                now,
                            )
                            .merge(&base)
                        });
                    }
                }
            }
        }
    }
    let h = hub.lock();
    let mut recorded = 0;
    for e in &events {
        if h.record_autopilot_event(e).map_err(ledger_err)?.is_some() {
            recorded += 1;
        }
    }
    Ok(recorded)
}

/// Base dos eventos da análise de um projeto (#215).
fn analysis_event(
    owner: &str,
    repo: &str,
    env_id: &str,
    session_id: Option<&str>,
    at: i64,
) -> AutopilotEvent {
    AutopilotEvent {
        at,
        scope: format!("project:{owner}/{repo}"),
        env_id: Some(env_id.to_string()),
        owner: Some(owner.to_string()),
        repo: Some(repo.to_string()),
        session_id: session_id.map(String::from),
        ..Default::default()
    }
}

/// Inicia a sessão de análise (#215) pelo `session.start_project` com
/// `analysis: true` e grava a rodada com a sessão; a recusa grava a rodada
/// sem sessão e com a falha (outra tentativa depois do prazo).
async fn start_analysis(
    hub: &SharedHub,
    port: &dyn EnvPort,
    a: AnalysisStart,
    now: i64,
) -> Result<Vec<AutopilotEvent>, String> {
    let params = json!({
        "owner": a.owner,
        "repo": a.repo,
        "prompt": a.prompt,
        "analysis": true,
    });
    let slug = format!("{}/{}", a.owner, a.repo);
    let base = AutopilotEvent {
        account_key: Some(a.account.clone()),
        ..analysis_event(&a.owner, &a.repo, &a.env_id, None, now)
    };
    match port
        .call(a.env_id.clone(), "session.start_project", params)
        .await
    {
        Ok(v) => {
            let sid = v.get("id").and_then(Value::as_str).map(String::from);
            let round = ct_hub_store::AnalysisRound {
                session_id: sid.clone(),
                failed_at: None,
                ..a.round
            };
            hub.lock()
                .save_autopilot_analysis(&round)
                .map_err(ledger_err)?;
            let what = if a.reason == plan::ANALYSIS_PLANNING {
                "planejamento da janela"
            } else {
                "a anterior falhou"
            };
            Ok(vec![AutopilotEvent {
                kind: plan::EV_ANALYSIS_STARTED.into(),
                reason: Some(a.reason.into()),
                session_id: sid,
                message: format!(
                    "{slug}: sessão de análise de dependências iniciada ({what}, {} {})",
                    round.pending.len(),
                    if round.pending.len() == 1 {
                        "issue"
                    } else {
                        "issues"
                    }
                ),
                ..base
            }])
        }
        // Canal caiu: tenta no próximo ciclo, sem contar como falha.
        Err((c, _))
            if c == ct_http::sync::CHANNEL_ENV_OFFLINE || c == ct_http::sync::CHANNEL_TIMEOUT =>
        {
            Ok(Vec::new())
        }
        Err((code, m)) => {
            let round = ct_hub_store::AnalysisRound {
                session_id: None,
                pending: Default::default(),
                failed_at: Some(now),
                ..a.round
            };
            hub.lock()
                .save_autopilot_analysis(&round)
                .map_err(ledger_err)?;
            Ok(vec![AutopilotEvent {
                kind: plan::EV_ANALYSIS_FAILED.into(),
                reason: Some(start_error_reason(code).into()),
                message: format!("{slug}: a sessão de análise não iniciou: {m}"),
                ..base
            }])
        }
    }
}

trait Merge {
    fn merge(self, base: &AutopilotEvent) -> AutopilotEvent;
}

impl Merge for AutopilotEvent {
    /// Completa os campos de contexto vazios com os de `base`.
    fn merge(mut self, base: &AutopilotEvent) -> AutopilotEvent {
        self.account_key = self.account_key.or_else(|| base.account_key.clone());
        self.env_id = self.env_id.or_else(|| base.env_id.clone());
        self.owner = self.owner.or_else(|| base.owner.clone());
        self.repo = self.repo.or_else(|| base.repo.clone());
        self.gh_number = self.gh_number.or(base.gh_number);
        self
    }
}

fn window_label(w: &str) -> &'static str {
    match w {
        "seven_day" => "semanal",
        _ => "janela de 5h",
    }
}

/// Resposta de `hub.autopilot.status`: o estado do agendador e o que ele
/// faria agora, para o painel (#185).
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AutopilotStatus {
    pub settings: AutopilotSettings,
    /// Último ciclo (ms); `None` = ainda não rodou desde que o hub subiu.
    pub last_tick_at: Option<i64>,
    pub now: i64,
    /// Contas com política e a decisão do orçamento agora (sem a chave na
    /// web).
    pub accounts: Vec<AutopilotAccountStatus>,
    /// Projetos com o modo autônomo ligado, na ordem do agendador.
    pub projects: Vec<ProjectPlan>,
    /// Sessões de implementação vivas nos ambientes autônomos.
    pub sessions: Vec<AutopilotSession>,
    pub parked: Vec<ParkedSession>,
    /// Eventos mais recentes, do mais novo para o mais velho.
    pub events: Vec<AutopilotEvent>,
    /// A branch de integração de cada projeto autônomo, com as issues à
    /// frente da base (#185).
    pub wip: Vec<AutonomyWip>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AutopilotAccountStatus {
    /// Chave da conta; na web, `conta-N`.
    pub account: String,
    pub decision: ct_core::plan::budget::BudgetDecision,
    /// Janela esgotada agora (limite real): `five_hour` ou `seven_day`.
    pub exhausted_window: Option<String>,
    pub exhausted_until: Option<i64>,
}

/// Monta o status (sem efeito nenhum). Na web, as chaves de conta viram
/// `conta-N` e saem dos eventos e das sessões estacionadas.
pub fn status(
    hub: &Hub,
    port: &dyn EnvPort,
    last_tick_at: Option<i64>,
    now: i64,
    web: bool,
    protocols: &Protocols,
) -> ct_ledger::Result<AutopilotStatus> {
    let mut s = snapshot(hub, port, now)?;
    // A versão lida no último ciclo (o status não chama o ambiente).
    for (id, e) in s.envs.iter_mut() {
        if e.online {
            set_protocol(e, protocols.get(id).copied());
        }
    }
    let Outcome { mut projects, .. } = plan::decide(&s);
    let autonomous: std::collections::BTreeSet<&str> = s
        .envs
        .iter()
        .filter(|(_, e)| e.autonomous)
        .map(|(id, _)| id.as_str())
        .collect();
    let sessions = s
        .sessions
        .iter()
        .filter(|x| {
            autonomous.contains(x.env_id.as_str()) && !x.session_id.starts_with("pendente-")
        })
        .cloned()
        .collect();
    let mut accounts: Vec<AutopilotAccountStatus> = s
        .accounts
        .iter()
        .filter_map(|(k, a)| {
            Some(AutopilotAccountStatus {
                account: k.clone(),
                decision: a.decision.clone()?,
                exhausted_window: a.exhausted.as_ref().map(|e| e.window.clone()),
                exhausted_until: a.exhausted.as_ref().map(|e| e.resets_at),
            })
        })
        .collect();
    let mut parked = s.parked.clone();
    let mut events = hub.list_autopilot_events(50, None)?;
    if web {
        let alias: std::collections::BTreeMap<String, String> = s
            .accounts
            .keys()
            .enumerate()
            .map(|(i, k)| (k.clone(), format!("conta-{}", i + 1)))
            .collect();
        let anon = |k: &str| alias.get(k).cloned().unwrap_or_else(|| "conta".into());
        for a in &mut accounts {
            a.account = anon(&a.account);
        }
        for p in &mut projects {
            p.account = p.account.as_deref().map(anon);
        }
        for p in &mut parked {
            p.account_key = anon(&p.account_key);
        }
        for e in &mut events {
            if let Some(k) = e.account_key.take() {
                let a = anon(&k);
                e.scope = e
                    .scope
                    .replace(&format!("account:{k}"), &format!("account:{a}"));
                e.account_key = Some(a);
            }
        }
    }
    Ok(AutopilotStatus {
        settings: s.settings,
        last_tick_at,
        now,
        accounts,
        projects,
        sessions,
        parked,
        events,
        wip: hub.autonomy_wip(None)?,
    })
}

/// `hub.autopilot.status|events|pause|resume|set` (#183),
/// `hub.autopilot.digest|wip` (#185) e `hub.autopilot.deps.set` (#215).
/// `web` = vindo do `/web/ws` (sem as chaves de conta).
pub(crate) async fn call(st: &HubState, method: &str, p: Value, web: bool) -> RpcResult {
    let e = |e: ct_ledger::LedgerError| (-32000, e.to_string());
    let now = ct_core::now_ms();
    let (st2, method2) = (st.clone(), method.to_string());
    let (v, changed) =
        tokio::task::spawn_blocking(move || -> Result<(Value, bool), (i64, String)> {
            let hub = st2.hub.lock();
            match method2.as_str() {
                "hub.autopilot.status" => {
                    let port = HubPort(st2.clone());
                    let v = status(
                        &hub,
                        &port,
                        st2.autopilot.last_tick_at(),
                        now,
                        web,
                        &st2.autopilot.protocols(),
                    )
                    .map_err(e)?;
                    Ok((json!(v), false))
                }
                "hub.autopilot.events" => {
                    let limit = p.get("limit").and_then(Value::as_u64).unwrap_or(50) as u32;
                    let before = p.get("before").and_then(Value::as_i64);
                    let mut v = hub.list_autopilot_events(limit, before).map_err(e)?;
                    if web {
                        for ev in &mut v {
                            if ev.account_key.take().is_some() && ev.scope.starts_with("account:") {
                                ev.scope = "account".into();
                            }
                        }
                    }
                    Ok((json!(v), false))
                }
                "hub.autopilot.pause" | "hub.autopilot.resume" => {
                    let paused = method2 == "hub.autopilot.pause";
                    let (s, changed) = hub.set_autopilot_paused(paused, now).map_err(e)?;
                    if changed {
                        let (kind, m) = if paused {
                            (
                                "paused",
                                "piloto automático pausado: nenhuma sessão nova inicia",
                            )
                        } else {
                            ("unpaused", "piloto automático retomado")
                        };
                        hub.record_autopilot_event(&event(kind, "hub".into(), m.into(), now))
                            .map_err(e)?;
                    }
                    Ok((json!(s), changed))
                }
                // Resumo da manhã (#185): os mais recentes; na web, sem a
                // chave da conta.
                "hub.autopilot.digest" => {
                    let limit = p.get("limit").and_then(Value::as_u64).unwrap_or(1) as u32;
                    let mut v = hub.list_digests(limit).map_err(e)?;
                    if web {
                        super::digest::anonymize(&hub, &mut v).map_err(e)?;
                    }
                    Ok((json!(v), false))
                }
                // Branch de integração dos projetos autônomos (#185), para a
                // Visão geral do projeto; `owner` e `repo` filtram.
                "hub.autopilot.wip" => {
                    let owner = p.get("owner").and_then(Value::as_str);
                    let repo = p.get("repo").and_then(Value::as_str);
                    let only = owner.zip(repo);
                    Ok((json!(hub.autonomy_wip(only).map_err(e)?), false))
                }
                // Correção manual de uma aresta de dependência (#215): vale
                // na hora e prevalece sobre a análise seguinte.
                "hub.autopilot.deps.set" => {
                    let owner = str_param(&p, "owner")?;
                    let repo = str_param(&p, "repo")?;
                    let int = |k: &str| {
                        p.get(k)
                            .and_then(Value::as_i64)
                            .filter(|n| *n > 0)
                            .ok_or_else(|| invalid(format!("{k} deve ser um número de issue")))
                    };
                    let number = int("number")?;
                    let blocker = int("blocker")?;
                    let edit = match str_param(&p, "action")? {
                        "add" => ct_hub_store::ManualEdit::Add,
                        "remove" => ct_hub_store::ManualEdit::Remove,
                        "reset" => ct_hub_store::ManualEdit::Reset,
                        a => {
                            return Err(invalid(format!(
                                "action inválida: {a} (use add, remove ou reset)"
                            )))
                        }
                    };
                    let reason = p.get("reason").and_then(Value::as_str).unwrap_or_default();
                    let proj = hub
                        .find_project(owner, repo)
                        .map_err(e)?
                        .ok_or_else(|| invalid(format!("projeto {owner}/{repo} não cadastrado")))?;
                    hub.set_dependency_manual(proj.id, number, blocker, edit, reason, now)
                        .map_err(|err| match err {
                            ct_ledger::LedgerError::Invalid(m) => invalid(m),
                            err => e(err),
                        })?;
                    let what = match edit {
                        ct_hub_store::ManualEdit::Add => "adicionada",
                        ct_hub_store::ManualEdit::Remove => "removida",
                        ct_hub_store::ManualEdit::Reset => "devolvida à análise",
                    };
                    let (o, r) = (&proj.gh_owner, &proj.gh_repo);
                    hub.record_autopilot_event(&AutopilotEvent {
                        reason: Some(str_param(&p, "action")?.to_string()),
                        owner: Some(o.clone()),
                        repo: Some(r.clone()),
                        gh_number: Some(number),
                        ..event(
                            "dependency_edited",
                            format!("item:{o}/{r}#{number}"),
                            format!("{o}/{r}#{number}: dependência de #{blocker} {what} à mão"),
                            now,
                        )
                    })
                    .map_err(e)?;
                    let deps = hub.autopilot_dependencies(proj.id).map_err(e)?;
                    Ok((json!({ "dependencies": deps }), true))
                }
                "hub.autopilot.set" => {
                    let num = |k: &str| -> Result<Option<u32>, (i64, String)> {
                        match p.get(k) {
                            None | Some(Value::Null) => Ok(None),
                            Some(v) => v
                                .as_u64()
                                .map(|n| Some(n.min(u32::MAX as u64) as u32))
                                .ok_or_else(|| invalid(format!("{k} deve ser um inteiro"))),
                        }
                    };
                    let max = num("max_sessions_per_env")?;
                    let idle = num("idle_timeout_min")?;
                    let attempts = num("max_ci_attempts")?;
                    let waiting = num("waiting_timeout_min")?;
                    if max.is_none() && idle.is_none() && attempts.is_none() && waiting.is_none() {
                        return Err(invalid(
                            "parâmetro obrigatório: max_sessions_per_env, idle_timeout_min, \
                             max_ci_attempts ou waiting_timeout_min",
                        ));
                    }
                    // Confere todos antes de gravar qualquer um.
                    if max.is_some_and(|n| {
                        !(1..=ct_hub_store::AUTOPILOT_MAX_PER_ENV_CEILING).contains(&n)
                    }) {
                        return Err(invalid(format!(
                            "sessões autônomas por ambiente: de 1 a {}",
                            ct_hub_store::AUTOPILOT_MAX_PER_ENV_CEILING
                        )));
                    }
                    if idle.is_some_and(|n| n > ct_hub_store::AUTOPILOT_IDLE_TIMEOUT_MAX_MIN) {
                        return Err(invalid(format!(
                            "minutos de sessão ociosa: de 0 a {}",
                            ct_hub_store::AUTOPILOT_IDLE_TIMEOUT_MAX_MIN
                        )));
                    }
                    if attempts.is_some_and(|n| n > ct_hub_store::AUTOPILOT_MAX_CI_ATTEMPTS_CEILING)
                    {
                        return Err(invalid(format!(
                            "tentativas de correção do CI: de 0 a {}",
                            ct_hub_store::AUTOPILOT_MAX_CI_ATTEMPTS_CEILING
                        )));
                    }
                    if waiting.is_some_and(|n| n > ct_hub_store::AUTOPILOT_WAITING_TIMEOUT_MAX_MIN)
                    {
                        return Err(invalid(format!(
                            "minutos em \"Aguardando você\": de 0 a {}",
                            ct_hub_store::AUTOPILOT_WAITING_TIMEOUT_MAX_MIN
                        )));
                    }
                    let mut s = hub.autopilot_settings().map_err(e)?;
                    if let Some(n) = max {
                        s = hub.set_autopilot_max_per_env(n, now).map_err(e)?;
                    }
                    if let Some(n) = idle {
                        s = hub.set_autopilot_idle_timeout(n, now).map_err(e)?;
                    }
                    if let Some(n) = attempts {
                        s = hub.set_autopilot_max_ci_attempts(n, now).map_err(e)?;
                    }
                    if let Some(n) = waiting {
                        s = hub.set_autopilot_waiting_timeout(n, now).map_err(e)?;
                    }
                    Ok((json!(s), true))
                }
                _ => Err((-32601, format!("método desconhecido: {method2}"))),
            }
        })
        .await
        .map_err(|e| (-32603, e.to_string()))??;
    if changed {
        st.autopilot_changed();
        st.autopilot.kick();
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_core::plan::budget::BudgetPolicy;
    use ct_core::plan::{EnvPlanReport, PlanAccount, PlanReading, PlanWindow};
    use ct_core::{ApprovalConfig, AutonomyConfig, Priority};
    use ct_hub_store::{HubProjectPatch, IssueAgent, NewHubProject};
    use ct_ledger::{GithubSnapshot, IssueRow};
    use std::sync::Mutex;

    /// Sábado, 2026-11-14 12:00 em GMT-3: fim de semana, faixa aberta.
    const SAB: i64 = 1_794_668_400_000;
    const H: i64 = 3_600_000;

    #[derive(Default)]
    struct FakePort {
        offline: bool,
        calls: Mutex<Vec<(String, String, Value)>>,
        /// Ambientes a que o ciclo perguntou a versão (`env.info`).
        infos: Mutex<Vec<String>>,
        /// Resposta de `session.start`; `None` = `{ "id": "s-<n>" }`.
        start_error: Option<(i64, String)>,
        /// Erro de `session.kill`; `None` = encerra.
        kill_error: Option<(i64, String)>,
        /// `protocol` do `env.info`; `None` = a versão atual (com o texto no
        /// `session.continue`).
        protocol: Option<&'static str>,
    }

    impl EnvPort for FakePort {
        fn online(&self, _: &str) -> bool {
            !self.offline
        }
        fn call(
            &self,
            env_id: String,
            method: &'static str,
            params: Value,
        ) -> Pin<Box<dyn Future<Output = RpcResult> + Send + '_>> {
            let n = params.get("gh_number").and_then(Value::as_i64).unwrap_or(0);
            // A versão (`env.info`) vai à parte: o ciclo pergunta a todo
            // ambiente de projeto autônomo (#215).
            if method == "env.info" {
                self.infos.lock().unwrap().push(env_id.clone());
            } else {
                self.calls
                    .lock()
                    .unwrap()
                    .push((env_id, method.into(), params.clone()));
            }
            let r = match (&self.start_error, method) {
                (Some(e), "session.start") => Err(e.clone()),
                (_, "session.start") => Ok(json!({ "id": format!("s-{n}") })),
                (_, "session.start_project") => Ok(json!({ "id": "s-0" })),
                (_, "session.kill") if self.kill_error.is_some() => {
                    Err(self.kill_error.clone().unwrap())
                }
                (_, "env.info") => Ok(json!({ "protocol": self.protocol.unwrap_or("2.22") })),
                _ => Ok(json!({})),
            };
            Box::pin(async move { r })
        }
    }

    fn issue(n: i64, labels: &[&str]) -> IssueRow {
        IssueRow {
            gh_number: n,
            title: format!("ACME-{n}"),
            state: "open".into(),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            url: String::new(),
            updated_at: 1,
            ..Default::default()
        }
    }

    fn reading(hub: &Hub, five: f64, now: i64) {
        hub.set_env_plan(
            "env-auto",
            &EnvPlanReport {
                account: Some(PlanAccount {
                    key: "conta-a".into(),
                    email: None,
                    org_name: None,
                    subscription_type: None,
                }),
                statusline: Default::default(),
                latest: Some(PlanReading {
                    read_at: now - 1000,
                    five_hour: Some(PlanWindow {
                        used_percentage: five,
                        resets_at: now + 2 * H,
                    }),
                    seven_day: Some(PlanWindow {
                        used_percentage: 10.0,
                        resets_at: now + 3 * 24 * H,
                    }),
                }),
            },
        )
        .unwrap();
    }

    /// Hub com `acme/acme-web` no modo autônomo em `env-auto`, a issue 123
    /// aprovada, P1 e com modelo, e a 124 sem rótulo.
    fn hub() -> SharedHub {
        let hub = Hub::open_in_memory().unwrap();
        hub.ingest("env-auto", "env-auto", &[]).unwrap();
        let p = hub
            .add_project(&NewHubProject {
                owner: "acme".into(),
                repo: "acme-web".into(),
                name: "acme-web".into(),
                base_branch: "develop".into(),
                protected_branches: vec!["develop".into(), "main".into()],
            })
            .unwrap();
        hub.set_env_autonomous("env-auto", true).unwrap();
        hub.add_assignment("acme", "acme-web", "env-auto", None)
            .unwrap();
        hub.update_project(
            "acme",
            "acme-web",
            &HubProjectPatch {
                autonomy: Some(AutonomyConfig {
                    enabled: true,
                    env_id: Some("env-auto".into()),
                    ..Default::default()
                }),
                approval: Some(ApprovalConfig {
                    label: "aprovada".into(),
                    required: true,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        hub.apply_github(
            &GithubSnapshot {
                project_id: p.project.id,
                issues: vec![issue(123, &["aprovada"]), issue(124, &[])],
                prs: vec![],
                ..Default::default()
            },
            "hub-id",
        )
        .unwrap();
        for n in [123, 124] {
            hub.set_priority(
                "acme",
                "acme-web",
                n,
                Some(Priority::P1),
                None,
                None,
                "hub-id",
            )
            .unwrap();
            hub.set_model(
                "acme",
                "acme-web",
                n,
                &IssueAgent {
                    model: Some("opus".into()),
                    effort: Some("high".into()),
                },
                None,
                None,
                "hub-id",
            )
            .unwrap();
        }
        hub.set_autopilot_policy("conta-a", Some(&BudgetPolicy::default()))
            .unwrap();
        reading(&hub, 10.0, SAB);
        SharedHub::new(hub)
    }

    #[tokio::test]
    async fn inicia_sem_prompt_e_registra_o_evento() {
        let hub = hub();
        let port = FakePort::default();
        let n = tick(&hub, &port, "hub-id", SAB).await.unwrap();
        // O início e o aviso de ambiente sem a análise (#215).
        assert_eq!(n, 2);
        let calls = port.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        let (env, method, params) = &calls[0];
        assert_eq!(
            (env.as_str(), method.as_str()),
            ("env-auto", "session.start")
        );
        assert_eq!(
            params,
            &json!({ "owner": "acme", "repo": "acme-web", "gh_number": 123,
                     "title": "ACME-123", "autonomous": true })
        );
        assert!(params.get("prompt").is_none() && params.get("override_approval").is_none());
        let ev = sched_events(&hub);
        assert_eq!(ev[0].kind, "started");
        assert_eq!(ev[0].session_id.as_deref(), Some("s-123"));
        assert_eq!(ev[0].gh_number, Some(123));

        // O ambiente ainda não sincronizou a sessão: o próximo ciclo não
        // inicia outra no mesmo ambiente.
        port.calls.lock().unwrap().clear();
        tick(&hub, &port, "hub-id", SAB + 60_000).await.unwrap();
        assert!(port.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn conta_sem_leitura_inicia_uma_sonda_so() {
        let hub = hub();
        // O ambiente conhece a conta, mas nenhuma sessão gravou o plano.
        hub.lock()
            .set_env_plan(
                "env-auto",
                &EnvPlanReport {
                    account: Some(PlanAccount {
                        key: "conta-a".into(),
                        email: None,
                        org_name: None,
                        subscription_type: None,
                    }),
                    statusline: Default::default(),
                    latest: None,
                },
            )
            .unwrap();
        hub.lock().set_autopilot_max_per_env(2, SAB).unwrap();
        let port = FakePort::default();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert_eq!(port.calls.lock().unwrap().len(), 1);
        let ev = sched_events(&hub);
        assert_eq!(ev[0].kind, "started");
        assert_eq!(ev[0].reason.as_deref(), Some(PROBE_REASON));
        assert!(ev[0].message.contains("sonda"));
        // Com a sonda viva (ainda não sincronizada), o ambiente tem vaga,
        // mas a conta espera a leitura dela: nenhum outro início.
        port.calls.lock().unwrap().clear();
        tick(&hub, &port, "hub-id", SAB + 60_000).await.unwrap();
        assert!(port.calls.lock().unwrap().is_empty());
        let ev = sched_events(&hub);
        assert_eq!(ev[0].kind, "refused");
        assert_eq!(ev[0].reason.as_deref(), Some("budget:no_reading"));
    }

    #[tokio::test]
    async fn erro_na_branch_de_integracao_recusa_uma_vez() {
        use ct_ledger::{OutboxEntry, ProjectChange, SyncChange};
        let hub = hub();
        let report = OutboxEntry {
            seq: 1,
            created_at: 1,
            change: SyncChange::Project(ProjectChange {
                owner: "acme".into(),
                repo: "acme-web".into(),
                name: "acme-web".into(),
                repo_path: "/tmp/acme-web".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
                created_at: 1,
                hlc: 1,
                state: None,
                error: None,
                applied_rev: Some(1),
                tracker: Default::default(),
                forge: Default::default(),
                branch_pattern: None,
                attribution: true,
                autonomy: Some(ct_core::AutonomyReport {
                    state: AutonomyState::Error,
                    branch: "wip/autonoma".into(),
                    base: "develop".into(),
                    message: Some("push de wip/autonoma recusado (403)".into()),
                    conflicts: vec![],
                    pr_url: None,
                    pr_pending: false,
                    at: 1,
                }),
            }),
        };
        hub.lock()
            .ingest("env-auto", "env-auto", &[report])
            .unwrap();
        let port = FakePort::default();
        for i in 0..3 {
            tick(&hub, &port, "hub-id", SAB + i * 60_000).await.unwrap();
        }
        assert!(port.calls.lock().unwrap().is_empty());
        let ev = sched_events(&hub);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].kind, "refused");
        assert_eq!(ev[0].reason.as_deref(), Some("autonomy_error"));
        assert_eq!(ev[0].scope, "project:acme/acme-web");
        assert!(ev[0].message.contains("403"));
        let w = hub.lock().autonomy_wip(None).unwrap();
        assert_eq!(
            w[0].error.as_deref(),
            Some("push de wip/autonoma recusado (403)")
        );
    }

    #[tokio::test]
    async fn pausado_nao_inicia_e_retomar_volta() {
        let hub = hub();
        let port = FakePort::default();
        hub.lock().set_autopilot_paused(true, SAB).unwrap();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert!(port.calls.lock().unwrap().is_empty());
        hub.lock().set_autopilot_paused(false, SAB).unwrap();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert_eq!(port.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn recusa_repetida_vira_um_evento_so() {
        let hub = hub();
        reading(&hub.lock(), 96.0, SAB);
        let port = FakePort::default();
        for i in 0..3 {
            tick(&hub, &port, "hub-id", SAB + i * 60_000).await.unwrap();
        }
        assert!(port.calls.lock().unwrap().is_empty());
        let ev = sched_events(&hub);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].kind, "refused");
        assert_eq!(ev[0].reason.as_deref(), Some("budget:five_hour_over_cap"));
        assert_eq!(ev[0].scope, "account:conta-a");
    }

    #[tokio::test]
    async fn falha_do_ambiente_vira_evento_com_o_codigo() {
        let hub = hub();
        let port = FakePort {
            start_error: Some((
                ct_http::sync::APPROVAL_REQUIRED,
                "aguardando aprovação".into(),
            )),
            ..Default::default()
        };
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        tick(&hub, &port, "hub-id", SAB + 60_000).await.unwrap();
        let ev = sched_events(&hub);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].kind, "start_failed");
        assert_eq!(ev[0].reason.as_deref(), Some("approval_required"));
    }

    #[tokio::test]
    async fn estaciona_no_limite_e_retoma_depois_do_reset() {
        let hub = hub();
        // Sessão autônoma ociosa da issue 123 no ambiente autônomo.
        {
            let h = hub.lock();
            let wi = h.find_work_item("acme", "acme-web", 123).unwrap().unwrap();
            h.conn()
                .execute(
                    "INSERT INTO session (id, env_id, work_item_id, tool, cwd, state, started_at,
                                          last_event_at)
                     VALUES ('s1', 'env-auto', ?1, 'claude', '/tmp/acme-web', 'idle', 1, 1)",
                    [wi.id],
                )
                .unwrap();
            reading(&h, 100.0, SAB);
        }
        let port = FakePort::default();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        let parked = hub.lock().list_parked().unwrap();
        assert_eq!(parked.len(), 1);
        assert_eq!(parked[0].resume_at, SAB + 2 * H + plan::RESUME_MARGIN_MS);
        assert!(port.calls.lock().unwrap().is_empty());

        // Depois do reset: `session.continue` e nenhum início no ciclo.
        let after = parked[0].resume_at + 1;
        tick(&hub, &port, "hub-id", after).await.unwrap();
        let calls = port.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].1, "session.continue");
        assert_eq!(calls[0].2, json!({ "session_id": "s1" }));
        assert!(hub.lock().list_parked().unwrap().is_empty());
        let kinds: Vec<String> = hub
            .lock()
            .list_autopilot_events(10, None)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert!(kinds.contains(&"parked".to_string()), "{kinds:?}");
        assert!(kinds.contains(&"resumed".to_string()), "{kinds:?}");
    }

    #[tokio::test]
    async fn status_mostra_fila_e_esconde_a_conta_na_web() {
        let hub = hub();
        let port = FakePort::default();
        let s = status(&hub.lock(), &port, None, SAB, false, &antigo()).unwrap();
        assert_eq!(s.projects.len(), 1);
        let p = &s.projects[0];
        assert_eq!(p.next, Some(123));
        assert_eq!(p.account.as_deref(), Some("conta-a"));
        let skip: Vec<_> = p.queue.iter().map(|q| q.skip.clone()).collect();
        assert_eq!(skip, vec![None, Some("not_approved".into())]);
        assert_eq!(s.accounts[0].account, "conta-a");
        // Status não tem efeito.
        assert!(port.calls.lock().unwrap().is_empty());

        let w = status(&hub.lock(), &port, None, SAB, true, &antigo()).unwrap();
        assert_eq!(w.accounts[0].account, "conta-1");
        assert_eq!(w.projects[0].account.as_deref(), Some("conta-1"));
    }

    #[tokio::test]
    async fn ambiente_offline_nao_chama_o_canal() {
        let hub = hub();
        let port = FakePort {
            offline: true,
            ..Default::default()
        };
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert!(port.calls.lock().unwrap().is_empty());
        let ev = sched_events(&hub);
        assert_eq!(ev[0].reason.as_deref(), Some("env_offline"));
    }

    #[tokio::test]
    async fn resumo_e_wip_pelo_ws_sem_a_conta_na_web() {
        let hub = hub();
        let s = status(
            &hub.lock(),
            &FakePort::default(),
            None,
            SAB,
            false,
            &antigo(),
        )
        .unwrap();
        assert_eq!(s.wip.len(), 1);
        assert_eq!(s.wip[0].branch, "wip/autonoma");
        // Segunda 09:00 em GMT-3, a semana seguinte ao `SAB`.
        let seg = SAB + 2 * 24 * H - 3 * H;
        reading(&hub.lock(), 10.0, seg);
        super::super::digest::run(&hub.lock(), seg)
            .unwrap()
            .unwrap();
        let st = HubState::new(hub, "ui", "hub", "hub-id");
        let desk = call(&st, "hub.autopilot.digest", json!({}), false)
            .await
            .unwrap();
        assert_eq!(desk[0]["usage"][0]["account"], "conta-a");
        let web = call(&st, "hub.autopilot.digest", json!({ "limit": 5 }), true)
            .await
            .unwrap();
        assert_eq!(web[0]["usage"][0]["account"], "conta-1");
        assert_eq!(web[0]["projects"][0]["repo"], "acme-web");
        let wip = call(
            &st,
            "hub.autopilot.wip",
            json!({ "owner": "acme", "repo": "acme-web" }),
            true,
        )
        .await
        .unwrap();
        assert_eq!(wip[0]["base"], "develop");
        assert!(crate::web::web_allowed("hub.autopilot.digest"));
        assert!(crate::web::web_allowed("hub.autopilot.wip"));
    }

    /// Sessão ociosa `id` da issue 123 em `env-auto`, iniciada em `started`
    /// e ociosa desde `since`.
    fn idle_session(hub: &SharedHub, id: &str, started: i64, since: i64) -> i64 {
        let h = hub.lock();
        let wi = h.find_work_item("acme", "acme-web", 123).unwrap().unwrap();
        h.conn()
            .execute(
                "INSERT INTO session (id, env_id, work_item_id, tool, cwd, state, started_at,
                                      last_event_at)
                 VALUES (?1, 'env-auto', ?2, 'claude', '/tmp/acme-web', 'idle', ?3, ?4)",
                rusqlite::params![id, wi.id, started, since],
            )
            .unwrap();
        wi.id
    }

    fn kills(port: &FakePort) -> Vec<Value> {
        port.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, m, _)| m == "session.kill")
            .map(|(_, _, p)| p.clone())
            .collect()
    }

    #[tokio::test]
    async fn encerra_a_sessao_autonoma_ociosa_com_a_issue_em_revisao() {
        let hub = hub();
        let wi = idle_session(&hub, "s1", SAB - H, SAB - 10 * 60_000);
        // Iniciada pelo agendador; a issue foi a `em_revisao` (PR aberto).
        hub.lock()
            .record_autopilot_event(&AutopilotEvent {
                session_id: Some("s1".into()),
                ..event(
                    "started",
                    "project:acme/acme-web".into(),
                    "x".into(),
                    SAB - H,
                )
            })
            .unwrap();
        hub.lock()
            .conn()
            .execute(
                "UPDATE work_item SET status = 'em_revisao' WHERE id = ?1",
                [wi],
            )
            .unwrap();
        let port = FakePort::default();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert_eq!(kills(&port), vec![json!({ "session_id": "s1" })]);
        let ev = sched_events(&hub);
        assert_eq!(ev[0].kind, "ended");
        assert_eq!(ev[0].reason.as_deref(), Some(plan::END_DONE));
        assert_eq!(ev[0].session_id.as_deref(), Some("s1"));
        assert_eq!(ev[0].scope, "item:acme/acme-web#123");
        // O ambiente ainda não sincronizou: o ciclo seguinte não encerra de
        // novo.
        port.calls.lock().unwrap().clear();
        tick(&hub, &port, "hub-id", SAB + 60_000).await.unwrap();
        assert!(kills(&port).is_empty());
    }

    #[tokio::test]
    async fn encerra_a_sessao_autonoma_ociosa_sem_pr_depois_do_limite() {
        let hub = hub();
        let wi = idle_session(&hub, "s1", SAB - H, SAB - 20 * 60_000);
        // Início autônomo da issue (feito à mão, pela UI) antes da sessão.
        hub.lock()
            .conn()
            .execute(
                "INSERT INTO event (uid, env_id, hlc, ts, project_id, work_item_id, type, payload)
                 SELECT 'u-auto', 'env-auto', 1, ?1, project_id, id, 'autonomy_session', '{}'
                 FROM work_item WHERE id = ?2",
                rusqlite::params![SAB - H - 1000, wi],
            )
            .unwrap();
        let port = FakePort::default();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert!(kills(&port).is_empty());
        // Ajuste pelo `hub.autopilot.set`: 15 minutos.
        let st = HubState::new(hub.clone(), "ui", "hub", "hub-id");
        let v = call(
            &st,
            "hub.autopilot.set",
            json!({ "idle_timeout_min": 15 }),
            false,
        )
        .await
        .unwrap();
        assert_eq!(v["idle_timeout_min"], 15);
        assert_eq!(v["max_sessions_per_env"], 1);
        assert!(call(
            &st,
            "hub.autopilot.set",
            json!({ "max_sessions_per_env": 2, "idle_timeout_min": 99_999 }),
            false,
        )
        .await
        .is_err());
        assert_eq!(
            hub.lock()
                .autopilot_settings()
                .unwrap()
                .max_sessions_per_env,
            1
        );
        assert!(call(&st, "hub.autopilot.set", json!({}), false)
            .await
            .is_err());
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert_eq!(kills(&port), vec![json!({ "session_id": "s1" })]);
        let ev = sched_events(&hub);
        assert_eq!(ev[0].kind, "ended");
        assert_eq!(ev[0].reason.as_deref(), Some(plan::END_IDLE));
        assert!(ev[0].message.contains("15 min"), "{}", ev[0].message);
    }

    #[tokio::test]
    async fn sessao_comum_ociosa_no_ambiente_autonomo_nao_encerra() {
        let hub = hub();
        let wi = idle_session(&hub, "s1", SAB - 10 * H, SAB - 9 * H);
        // O início autônomo veio depois desta sessão: ela não é autônoma.
        hub.lock()
            .conn()
            .execute(
                "INSERT INTO event (uid, env_id, hlc, ts, project_id, work_item_id, type, payload)
                 SELECT 'u-auto', 'env-auto', 1, ?1, project_id, id, 'autonomy_session', '{}'
                 FROM work_item WHERE id = ?2",
                rusqlite::params![SAB - 5 * H, wi],
            )
            .unwrap();
        hub.lock()
            .conn()
            .execute(
                "UPDATE work_item SET status = 'em_revisao' WHERE id = ?1",
                [wi],
            )
            .unwrap();
        let port = FakePort::default();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert!(kills(&port).is_empty());
    }

    #[tokio::test]
    async fn falha_ao_encerrar_vira_um_evento_so() {
        let hub = hub();
        let wi = idle_session(&hub, "s1", SAB - H, SAB - 10 * 60_000);
        hub.lock()
            .record_autopilot_event(&AutopilotEvent {
                session_id: Some("s1".into()),
                ..event(
                    "started",
                    "project:acme/acme-web".into(),
                    "x".into(),
                    SAB - H,
                )
            })
            .unwrap();
        hub.lock()
            .conn()
            .execute(
                "UPDATE work_item SET status = 'em_revisao' WHERE id = ?1",
                [wi],
            )
            .unwrap();
        let port = FakePort {
            kill_error: Some((-32602, "sessão s1 não está rodando neste daemon".into())),
            ..Default::default()
        };
        // Falhou: espera `PENDING_END_MS` antes de tentar de novo, e a falha
        // repetida não vira outro evento.
        for i in 0..3 {
            tick(&hub, &port, "hub-id", SAB + i * 60_000).await.unwrap();
        }
        assert_eq!(kills(&port).len(), 1);
        tick(&hub, &port, "hub-id", SAB + PENDING_END_MS + 1)
            .await
            .unwrap();
        assert_eq!(kills(&port).len(), 2);
        let ev = sched_events(&hub);
        let failed: Vec<_> = ev.iter().filter(|e| e.kind == "end_failed").collect();
        assert_eq!(failed.len(), 1, "{ev:?}");
        assert_eq!(failed[0].reason.as_deref(), Some(plan::END_DONE));
        assert!(failed[0].message.contains("não está rodando"));
    }
    // --- Fechamento autônomo (#184) ---

    use ct_ledger::{
        CheckSource, ChecksRead, PrCheck, PrChecksFetch, PrChecksSnapshot, PrReviews, PrRow,
    };

    /// `env-auto` no protocolo 2.22 (sem a análise, #215), como lido no
    /// último ciclo.
    fn antigo() -> Protocols {
        Protocols::from([("env-auto".to_string(), (2, 22))])
    }

    /// Eventos do agendador sem o aviso de ambiente sem a análise (#215),
    /// que os testes anteriores a ela não esperam.
    fn sched_events(hub: &SharedHub) -> Vec<AutopilotEvent> {
        hub.lock()
            .list_autopilot_events(10, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind != plan::EV_ANALYSIS_UNSUPPORTED)
            .collect()
    }

    fn calls_of(port: &FakePort, method: &str) -> Vec<Value> {
        port.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, m, _)| m == method)
            .map(|(_, _, p)| p.clone())
            .collect()
    }

    /// Sessão autônoma `s1` (iniciada pelo agendador) ociosa na issue 123.
    fn autonomous_idle(hub: &SharedHub, since: i64) -> i64 {
        let wi = idle_session(hub, "s1", SAB - H, since);
        hub.lock()
            .record_autopilot_event(&AutopilotEvent {
                session_id: Some("s1".into()),
                ..event(
                    "started",
                    "project:acme/acme-web".into(),
                    "x".into(),
                    SAB - H,
                )
            })
            .unwrap();
        wi
    }

    /// O espelho com o PR #9 da issue 123 (`base`, `state`, `head_sha`) e
    /// os checks do head (`conclusions`; `None` = em andamento), com as
    /// reviews lidas (sem nada pendente).
    fn mirror_pr(
        hub: &SharedHub,
        wi: i64,
        base: &str,
        state: ct_core::PrState,
        head_sha: &str,
        conclusions: &[Option<&str>],
    ) {
        let h = hub.lock();
        let p = h.find_project("acme", "acme-web").unwrap().unwrap();
        let updated_at = SAB - 60_000;
        let checks: Vec<PrCheck> = conclusions
            .iter()
            .enumerate()
            .map(|(i, c)| PrCheck {
                name: format!("job-{i}"),
                source: CheckSource::CheckRun,
                conclusion: c.map(String::from),
                url: None,
                job_id: Some(100 + i as i64),
            })
            .collect();
        h.apply_github(
            &GithubSnapshot {
                project_id: p.id,
                issues: vec![issue(123, &["aprovada"]), issue(124, &["aprovada"])],
                prs: vec![PrRow {
                    number: 9,
                    work_item_id: wi,
                    head: "feat/123-acme".into(),
                    base: base.into(),
                    state,
                    url: "https://github.com/acme/acme-web/pull/9".into(),
                    updated_at,
                    head_sha: Some(head_sha.into()),
                }],
                pr_checks: Some(PrChecksSnapshot {
                    open: if state == ct_core::PrState::Open {
                        vec![9]
                    } else {
                        vec![]
                    },
                    updates: vec![PrChecksFetch {
                        pr_number: 9,
                        head: "feat/123-acme".into(),
                        base: base.into(),
                        head_sha: head_sha.into(),
                        runs: Some(ChecksRead { checks, etag: None }),
                        statuses: None,
                    }],
                }),
                synced_at: SAB - 60_000,
                ..Default::default()
            },
            "hub-id",
        )
        .unwrap();
        if state == ct_core::PrState::Open {
            h.apply_pr_reviews(
                p.id,
                &[PrReviews {
                    number: 9,
                    pr_updated_at: updated_at,
                    threads: vec![],
                    changes_requested: vec![],
                }],
            )
            .unwrap();
        }
    }

    fn kinds(hub: &SharedHub) -> Vec<(String, Option<String>)> {
        hub.lock()
            .list_autopilot_events(50, None)
            .unwrap()
            .into_iter()
            .map(|e| (e.kind, e.reason))
            .collect()
    }

    /// Critério de aceite: a falha volta ao agente sem ação humana; com o
    /// head novo verde, o hub pede o merge na wip; mesclado, encerra.
    #[tokio::test]
    async fn falha_volta_ao_agente_verde_pede_merge_e_mesclado_encerra() {
        use ct_core::PrState::{Merged, Open};
        let hub = hub();
        let wi = autonomous_idle(&hub, SAB - 2 * 60_000);
        let port = FakePort::default();
        // CI pendente: espera, não encerra (nem depois da folga do
        // `pr_aberto`).
        mirror_pr(&hub, wi, "wip/autonoma", Open, "a1b2c3d4e5", &[None]);
        tick(&hub, &port, "hub-id", SAB + 10 * 60_000)
            .await
            .unwrap();
        assert!(kills(&port).is_empty());
        assert!(calls_of(&port, "session.continue").is_empty());

        // Falhou: o pedido de correção vai ao agente.
        mirror_pr(
            &hub,
            wi,
            "wip/autonoma",
            Open,
            "a1b2c3d4e5",
            &[Some("failure")],
        );
        tick(&hub, &port, "hub-id", SAB + 11 * 60_000)
            .await
            .unwrap();
        let sent = calls_of(&port, "session.continue");
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["session_id"], "s1");
        let text = sent[0]["text"].as_str().unwrap();
        assert!(text.starts_with(plan::FEEDBACK_REQUEST), "{text}");
        assert!(
            text.contains("<<<DADOS>>>") || text.contains("Falhou: `job-0`"),
            "{text}"
        );
        assert!(kills(&port).is_empty());
        assert!(kinds(&hub).contains(&("feedback_sent".into(), Some(plan::FEEDBACK_CI.into()))));
        let ev = hub.lock().list_autopilot_events(1, None).unwrap();
        assert!(ev[0].message.contains("a1b2c3d") && ev[0].message.contains("1 de 3"));
        // O mesmo head não é reenviado.
        tick(&hub, &port, "hub-id", SAB + 12 * 60_000)
            .await
            .unwrap();
        assert_eq!(calls_of(&port, "session.continue").len(), 1);

        // Corrigido: head novo, verde. O hub pede o merge uma vez.
        mirror_pr(
            &hub,
            wi,
            "wip/autonoma",
            Open,
            "f6e5d4c3b2",
            &[Some("success")],
        );
        tick(&hub, &port, "hub-id", SAB + 13 * 60_000)
            .await
            .unwrap();
        tick(&hub, &port, "hub-id", SAB + 14 * 60_000)
            .await
            .unwrap();
        let sent = calls_of(&port, "session.continue");
        assert_eq!(sent.len(), 2, "{sent:?}");
        let text = sent[1]["text"].as_str().unwrap();
        assert!(
            text.contains("gh pr merge 9 --rebase") && text.contains("wip/autonoma"),
            "{text}"
        );
        assert!(kinds(&hub).contains(&("merge_requested".into(), Some(plan::MERGE_GREEN.into()))));
        assert!(kills(&port).is_empty());

        // Mesclado na wip: a issue fica em revisão e a sessão é encerrada.
        mirror_pr(
            &hub,
            wi,
            "wip/autonoma",
            Merged,
            "f6e5d4c3b2",
            &[Some("success")],
        );
        hub.lock()
            .conn()
            .execute(
                "UPDATE work_item SET status = 'em_revisao' WHERE id = ?1",
                [wi],
            )
            .unwrap();
        tick(&hub, &port, "hub-id", SAB + 15 * 60_000)
            .await
            .unwrap();
        assert_eq!(kills(&port), vec![json!({ "session_id": "s1" })]);
        assert!(kinds(&hub).contains(&("ended".into(), Some(plan::END_DONE.into()))));
    }

    /// Critério de aceite: depois de N tentativas, a issue fica bloqueada
    /// com o motivo e o agendador inicia a próxima.
    #[tokio::test]
    async fn tentativas_esgotadas_bloqueiam_e_o_agendador_segue() {
        use ct_core::PrState::Open;
        let hub = hub();
        let wi = autonomous_idle(&hub, SAB - 2 * 60_000);
        hub.lock().set_autopilot_max_ci_attempts(1, SAB).unwrap();
        let port = FakePort::default();
        mirror_pr(
            &hub,
            wi,
            "wip/autonoma",
            Open,
            "aaaaaaa1",
            &[Some("failure")],
        );
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert_eq!(calls_of(&port, "session.continue").len(), 1);
        // A correção falhou de novo, com a tentativa esgotada.
        mirror_pr(
            &hub,
            wi,
            "wip/autonoma",
            Open,
            "aaaaaaa2",
            &[Some("failure")],
        );
        tick(&hub, &port, "hub-id", SAB + 60_000).await.unwrap();
        assert_eq!(calls_of(&port, "session.continue").len(), 1);
        assert_eq!(kills(&port), vec![json!({ "session_id": "s1" })]);
        let item = hub.lock().work_item(wi).unwrap();
        assert_eq!(item.status, ct_core::WorkItemStatus::Bloqueado);
        let ev = hub.lock().list_autopilot_events(1, None).unwrap();
        assert_eq!(ev[0].kind, "blocked");
        assert_eq!(ev[0].reason.as_deref(), Some(plan::BLOCK_ATTEMPTS));
        assert!(ev[0].message.contains("1 tentativa"), "{}", ev[0].message);
        assert!(hub.lock().autopilot_close_states().unwrap().is_empty());
        // O motivo aparece no resumo da manhã.
        let d = hub.lock().digest_projects(0, SAB + 2 * 60_000).unwrap();
        assert_eq!(d[0].blocked.len(), 1);
        assert!(
            d[0].blocked[0]
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("CI do PR #9")),
            "{:?}",
            d[0].blocked
        );
        // O ambiente sincroniza o fim da sessão: a vaga abre e a próxima
        // issue aprovada inicia (a bloqueada fica de fora).
        hub.lock()
            .conn()
            .execute("UPDATE session SET state = 'exited' WHERE id = 's1'", [])
            .unwrap();
        tick(&hub, &port, "hub-id", SAB + 2 * 60_000).await.unwrap();
        let starts = calls_of(&port, "session.start");
        assert_eq!(starts.len(), 1, "{starts:?}");
        assert_eq!(starts[0]["gh_number"], 124);
        assert_eq!(
            hub.lock().work_item(wi).unwrap().status,
            ct_core::WorkItemStatus::Bloqueado
        );
    }

    /// Critério de aceite: parada em "Aguardando você" além do prazo é
    /// encerrada e a issue fica bloqueada com o motivo.
    #[tokio::test]
    async fn aguardando_voce_alem_do_prazo_bloqueia_com_o_motivo() {
        let hub = hub();
        let wi = autonomous_idle(&hub, SAB - H);
        {
            let h = hub.lock();
            h.conn()
                .execute("UPDATE session SET state = 'running' WHERE id = 's1'", [])
                .unwrap();
            h.conn()
                .execute(
                    "INSERT INTO event (uid, env_id, hlc, ts, project_id, work_item_id, type,
                                        payload)
                     SELECT 'u-nh', 'env-auto', 1, ?1, project_id, id, 'status_changed',
                            '{\"from\":\"em_execucao\",\"to\":\"aguardando_voce\",\"cause\":\"needs_human\"}'
                     FROM work_item WHERE id = ?2",
                    rusqlite::params![SAB - 25 * 60_000, wi],
                )
                .unwrap();
            h.conn()
                .execute(
                    "UPDATE work_item SET status = 'aguardando_voce' WHERE id = ?1",
                    [wi],
                )
                .unwrap();
        }
        let port = FakePort::default();
        // 30 min de prazo: ainda não.
        hub.lock().set_autopilot_waiting_timeout(30, SAB).unwrap();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert!(kills(&port).is_empty());
        // 20 min (o padrão): bloqueia.
        hub.lock().set_autopilot_waiting_timeout(20, SAB).unwrap();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert_eq!(kills(&port), vec![json!({ "session_id": "s1" })]);
        let item = hub.lock().work_item(wi).unwrap();
        assert_eq!(item.status, ct_core::WorkItemStatus::Bloqueado);
        let ev = hub.lock().list_autopilot_events(1, None).unwrap();
        assert_eq!(ev[0].kind, "blocked");
        assert_eq!(ev[0].reason.as_deref(), Some(plan::BLOCK_WAITING));
        let d = hub.lock().digest_projects(0, SAB + 60_000).unwrap();
        assert!(
            d[0].blocked[0]
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("aguardando você há mais de 20 min")),
            "{:?}",
            d[0].blocked
        );
        // O encerramento ainda não sincronizou: não encerra de novo.
        tick(&hub, &port, "hub-id", SAB + 60_000).await.unwrap();
        assert_eq!(kills(&port).len(), 1);
    }

    /// Critério de aceite: o hub não pede merge de PR com outra base.
    #[tokio::test]
    async fn pr_com_outra_base_nao_recebe_pedido_de_merge() {
        use ct_core::PrState::Open;
        let hub = hub();
        let wi = autonomous_idle(&hub, SAB - 10 * 60_000);
        mirror_pr(&hub, wi, "develop", Open, "c0ffee01", &[Some("success")]);
        let port = FakePort::default();
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert!(calls_of(&port, "session.continue").is_empty());
        // O comportamento anterior: encerra como `pr_aberto`.
        assert_eq!(kills(&port), vec![json!({ "session_id": "s1" })]);
    }

    /// #215, de ponta a ponta no hub: com o ambiente 2.24, a janela aberta
    /// inicia a sessão de análise (não a implementação); a gravação das
    /// dependências conclui o planejamento e a 123 inicia; no fim da janela
    /// a análise é encerrada e a rodada fecha.
    #[tokio::test]
    async fn analise_inicia_grava_libera_a_fila_e_fecha_no_fim_da_janela() {
        let hub = hub();
        let port = FakePort {
            protocol: Some("2.24"),
            ..Default::default()
        };
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        let starts = calls_of(&port, "session.start_project");
        assert_eq!(starts.len(), 1, "{:?}", port.calls.lock().unwrap());
        assert!(calls_of(&port, "session.start").is_empty());
        assert_eq!(starts[0]["analysis"], true);
        assert_eq!(starts[0]["owner"], "acme");
        let prompt = starts[0]["prompt"].as_str().unwrap();
        assert!(prompt.contains("- #123 ACME-123 (P1)"), "{prompt}");
        assert!(
            prompt.contains("gh issue view <número> -R acme/acme-web"),
            "{prompt}"
        );
        let pid = hub
            .lock()
            .find_project("acme", "acme-web")
            .unwrap()
            .unwrap()
            .id;
        let round = hub.lock().autopilot_analysis(pid).unwrap().unwrap();
        assert_eq!(round.session_id.as_deref(), Some("s-0"));
        assert_eq!(round.planned_at, None);
        assert_eq!(round.pending.keys().copied().collect::<Vec<_>>(), vec![123]);
        let ev = hub.lock().list_autopilot_events(10, None).unwrap();
        assert_eq!(ev[0].kind, plan::EV_ANALYSIS_STARTED);
        assert_eq!(ev[0].reason.as_deref(), Some(plan::ANALYSIS_PLANNING));

        // Planejamento em andamento: nada inicia.
        port.calls.lock().unwrap().clear();
        tick(&hub, &port, "hub-id", SAB + 60_000).await.unwrap();
        assert!(port.calls.lock().unwrap().is_empty());

        // A sessão grava (o que a rota de agente faz): a 123 inicia.
        let set = ct_hub_store::DependencySet {
            items: vec![ct_hub_store::DependencyInput {
                number: 123,
                blocked_by: vec![],
            }],
            order: vec![123],
        };
        let r = hub
            .lock()
            .set_dependencies_from_analysis(pid, &set, SAB + 90_000)
            .unwrap();
        assert!(r.planned);
        tick(&hub, &port, "hub-id", SAB + 120_000).await.unwrap();
        assert_eq!(calls_of(&port, "session.start").len(), 1);
        let s = status(
            &hub.lock(),
            &port,
            None,
            SAB + 120_000,
            false,
            &Protocols::from([("env-auto".to_string(), (2, 24))]),
        )
        .unwrap();
        assert_eq!(s.projects[0].analysis.as_ref().unwrap().state, "ready");
        assert_eq!(s.projects[0].queue[0].order, Some(1));

        // Segunda, 08:01: a faixa comercial fecha a janela.
        port.calls.lock().unwrap().clear();
        let segunda = SAB + 2 * 24 * H - 4 * H + 60_000;
        reading(&hub.lock(), 10.0, segunda);
        tick(&hub, &port, "hub-id", segunda).await.unwrap();
        assert_eq!(kills(&port), vec![json!({ "session_id": "s-0" })]);
        assert!(hub.lock().autopilot_analysis(pid).unwrap().is_none());
        let ev = hub.lock().list_autopilot_events(10, None).unwrap();
        assert!(
            ev.iter().any(|e| e.kind == plan::EV_ANALYSIS_ENDED),
            "{ev:?}"
        );
    }

    #[tokio::test]
    async fn ambiente_antigo_encerra_como_antes_e_avisa_uma_vez() {
        use ct_core::PrState::Open;
        let hub = hub();
        let wi = autonomous_idle(&hub, SAB - 10 * 60_000);
        mirror_pr(
            &hub,
            wi,
            "wip/autonoma",
            Open,
            "c0ffee01",
            &[Some("failure")],
        );
        let port = FakePort {
            protocol: Some("2.21"),
            ..Default::default()
        };
        tick(&hub, &port, "hub-id", SAB).await.unwrap();
        assert!(calls_of(&port, "session.continue").is_empty());
        assert_eq!(kills(&port), vec![json!({ "session_id": "s1" })]);
        tick(&hub, &port, "hub-id", SAB + 60_000).await.unwrap();
        let outdated: Vec<_> = kinds(&hub)
            .into_iter()
            .filter(|(_, r)| r.as_deref() == Some(plan::ENV_OUTDATED))
            .collect();
        assert_eq!(outdated.len(), 1);
    }

    #[tokio::test]
    async fn ajustes_do_fechamento_pelo_set() {
        let hub = hub();
        let st = HubState::new(hub.clone(), "ui", "hub", "hub-id");
        let v = call(
            &st,
            "hub.autopilot.set",
            json!({ "max_ci_attempts": 5, "waiting_timeout_min": 0 }),
            false,
        )
        .await
        .unwrap();
        assert_eq!(v["max_ci_attempts"], 5);
        assert_eq!(v["waiting_timeout_min"], 0);
        assert_eq!(v["idle_timeout_min"], 30);
        for bad in [
            json!({ "max_ci_attempts": 11 }),
            json!({ "waiting_timeout_min": 2000, "max_ci_attempts": 1 }),
            json!({ "max_sessions_per_env": 0, "max_ci_attempts": 1 }),
        ] {
            assert!(call(&st, "hub.autopilot.set", bad, false).await.is_err());
        }
        let s = hub.lock().autopilot_settings().unwrap();
        assert_eq!((s.max_ci_attempts, s.waiting_timeout_min), (5, 0));
    }
}
