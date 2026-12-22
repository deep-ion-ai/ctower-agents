//! `cthubd`: o hub, plano de controle do Control Tower (spec do hub como
//! plano de controle, épico #183). Guarda a visão consolidada em `hub.db`,
//! tira snapshots, sincroniza com o GitHub todos os projetos e serve:
//!
//! - `/sync/push`, `/sync/config` e `/sync/query/decisions` com o token de
//!   sync de cada ambiente (`cthubd add-env`), e com ele o canal reverso
//!   `/sync/channel` (`channel`, #198);
//! - `/ws` com o token de UI do hub (`hub.*`, `github.*`);
//! - com `[web] enabled`, a UI web embutida (`/`, `/assets/*`), o login
//!   web (`/web/login|logout|me`, `web_auth`, #200) e o `/web/ws` com a
//!   lista de permissões da web (`web`, #199);
//! - `/healthz` sem autenticação.
//!
//! Requisição vinda pela Cloudflare (`Cf-Connecting-IP`) só alcança as rotas
//! web: `/ws`, `/sync/*` e `/agent/v1/*` respondem `404` (spec da PWA §3.2).
//!
//! Não roda sessões, PTY, hooks nem MCP: esses são do `ctowerd`.

mod agent;
pub mod autopilot;
pub mod backup;
pub mod channel;
pub mod cli;
pub mod config;
pub mod docs_backup;
pub mod epic_run;
pub mod github;
pub mod ideas;
pub mod methods;
pub mod migrate;
pub mod push;
pub mod release;
pub mod remote;
pub mod rename;
pub mod resources;
pub mod secrets;
mod sync;
pub mod update;
pub mod web;
pub mod web_auth;
pub mod wip;
pub mod ws;

use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Router;
use ct_hub_store::SharedHub;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::broadcast;

/// Versão do protocolo UI ⇄ hub (`hub.info`), independente da do ambiente.
/// 1.2 (#328): `hub.projects.impact` e `hub.workitem.history {
/// include_sub_issues }`. 1.3 (fase 1 do épico #205): `HubSession.rc_session_id`
/// (#197), `hub.web.sessions.list|revoke` (#200) e
/// `hub.push.vapid_key|subscribe|list|update|remove|test` (#203). 1.4
/// (fase 2 do épico #205): `HubEnv.online` e o push `env.online` (canal
/// reverso, #198), `hub.env.call` e o push `env.push` (#343). 1.5 (épico
/// #353, Jira e GitLab): `tracker`, `forge`, `branch_pattern`, `attribution`
/// e `sync_env_id` em `HubProject`, `ref` (referência pronta do work item) no
/// ranking, na saúde e nas propostas, o status do rastreador, as regras do
/// agente e as sprints do espelho. 1.6 (#421): `hub.update.get|check|start|rollback`
/// e o push `hub.update.status` (atualizar o hub pela UI). 1.7 (#457): status
/// `aguardando_epico` do work item (sub-issue à espera do merge do épico).
/// 1.8 (#440): `docs` em `HubProject` e em `hub.projects.add|update`, e
/// `HubInfo.docs_dir`. 1.9 (#442): backup dos docs — `BackupConfigView.docs`,
/// `docs_*` no `hub.backup.set`, `what` no `hub.backup.run` e os avisos
/// `docs_backup_failed|stale|too_large` em `hub.status`. 1.10 (#434):
/// `hub.workitem.body` (descrição da issue lida no rastreador, sem gravar).
/// 1.11 (#90): `failures` e `failing_since` no `SyncState` (falhas seguidas
/// do sync do projeto). 1.12 (#148): `hub.tracker.add_issue` (issue do
/// Jira pelo ID, pelo ambiente de sync). 1.13 (#166): `session_templates`
/// em `HubProject` e em `hub.projects.add|update` (templates do prompt
/// inicial do projeto). 1.14 (#180): `hub.autopilot.policy.get|set|preview`
/// (política de orçamento do piloto automático por conta). 1.15 (#181): modo
/// autônomo — `autonomy` e `autonomy_report` em `HubProject`, `autonomy` em
/// `hub.projects.update`, `HubEnv.autonomous` e `hub.envs.set_autonomous`.
/// 1.16 (#182): modelo e esforço por issue — `model` e `effort` em
/// `HubWorkItem`, `hub.workitem.set_model`, a proposta `model` e o `value`
/// (com `chosen` na proposta) em `hub.proposals.decide`.
/// 1.17 (#126): `wip_limits` em `HubProject` e em `hub.projects.update`,
/// `wip` em `HubProjectView` e o erro `WIP_LIMIT_REACHED` (-32051) no
/// `session.start` automático pelo canal (limite de trabalho em andamento).
/// 1.18 (#124): `approval` em `HubProject` e em `hub.projects.add|update`
/// (rótulo de aprovação do projeto, exigido ou não para iniciar sessão).
/// 1.19 (#183): agendador do piloto automático —
/// `hub.autopilot.status|events|pause|resume|set` e o push
/// `hub.autopilot.changed`.
/// 1.20 (#185): painel e resumo da manhã do piloto automático —
/// `hub.autopilot.digest|wip`, `wip` em `AutopilotStatus`,
/// `digest_at_min` em `BudgetPolicy` e o evento `morning_digest` da Web
/// Push.
/// 1.21 (#129): checks do head do PR no espelho — `pr_checks` (resumo:
/// situação, contagens e texto) no `WorkItemSummary` do `hub.tree.get`, e o
/// `ci` de `AutonomyWip` e `DigestProject` preenchido com o resumo dos checks
/// do PR da branch de integração.
/// 1.22 (#130): `hub.workitem.pr_feedback` (threads de review não
/// resolvidas e pedidos de mudança dos PRs do item, do espelho, com a marca
/// de autor externo).
/// 1.23 (#184): fechamento autônomo da issue — `max_ci_attempts` e
/// `waiting_timeout_min` em `AutopilotSettings` e no `hub.autopilot.set`, os
/// eventos `feedback_sent`, `merge_requested`, `blocked` e `continue_failed`
/// do agendador (e o escopo `env:`), e `reason` em `DigestIssue` (o motivo da
/// issue bloqueada).
/// 1.24 (#204): sessão de release — `release` em `HubProject` e em
/// `hub.projects.update` (só GitHub + GitHub), `release` em
/// `SessionTemplates` e `hub.release.status` (prévia do botão "Criar
/// release", com o token do hub, só leitura).
/// 1.25 (#215): análise de dependências do piloto automático — na fila de
/// `ProjectPlan`, os skips `blocked_by`, `dependency_cycle` e
/// `analysis_pending`, `blocked_by`, `dependencies` e `order` em
/// `QueueItem`, `analysis` e `analysis_unsupported` em `ProjectPlan`, o
/// bloqueio `analysis`, `hub.autopilot.deps.set` (também na web), os eventos
/// `analysis_*`, `dependency_*` e `dependency_edited`, `waiting_blocker` em
/// `DigestProject` e `analysis` em `SessionTemplates`.
/// 1.26 (#298): execução de épico — `hub.epic_run.list|status|events|start|
/// approve|replan|pause|interrupt|resume|cancel|set_parallel|decide|handback`
/// (também na web), o push `hub.epic_run.changed` e o skip `epic_run` do
/// piloto (#303).
/// 1.27 (#341): `ended_since` no `hub.epic_run.list` (as encerradas desde
/// então, para o histórico), `hub.epic_run.set_code_review` (liga ou
/// desliga o `/code-review` da integração depois da aprovação), `epic_pr`
/// no `hub.epic_run.status`, a origem `plano_falhou` dos pedidos e os
/// eventos `wip_ready`, `revived` e `plan_revived`.
/// 1.28 (#355): `hub.projects.release` (última release publicada e PRs
/// mesclados na base depois dela, por projeto, lidos do espelho do hub).
/// 1.29 (#354): `hub.control_room.projects` (PRs/MRs abertos com o resumo
/// dos checks e execuções de épico ativas com o progresso e o motivo de
/// parada, de todos os projetos; também na web) e o push
/// `hub.control_room.changed` (`ControlRoomChanged`).
/// 1.30 (#131): `checks` (os do head dos PRs abertos) em
/// `hub.workitem.pr_feedback` (`HubPrFeedback`), que passa a valer também
/// na web, e `hub.workitem.check_log` (fim do log de um job do Actions,
/// lido na hora, também na web).
/// 1.31 (#134): `hub.workitem.pr_feedback` traz os checks e o review dos MRs
/// do GitLab (vindos do ambiente de sync no `pr_mirror`) e o
/// `hub.workitem.check_log` lê o log do job do MR pelo ambiente de sync.
/// 1.32 (#379): `hub.resources.get` (recursos da máquina do hub, também na
/// web) e `HubEnv.resources` (último retrato dos recursos que o ambiente
/// enviou, com `reported_at`) em `hub.envs.list` e `hub.dashboard.get`.
/// 1.33 (#395): `log` e `cycle_error` (log do motor e erro ativo do ciclo)
/// no `hub.epic_run.status`, os eventos `cycle_failed` e `cycle_recovered` e
/// a parada `motor_travado` no `hub.control_room.projects`.
/// 1.34 (#396): `integration_pr_floor` em `EpicRun` (o PR de integração de
/// uma execução anterior não conclui a nova) e a origem `wip_conflito` dos
/// pedidos (respostas `conferir_de_novo` e `seguir`).
/// 1.35 (#422): `hub.projects.sync` (sync de um projeto GitHub com o espelho
/// do hub, sob demanda, só no app desktop).
/// 1.36 (#423): `hub.projects.rename` (troca o repositório de um projeto
/// GitHub, com o histórico) e `moved` no `hub.status` (projetos cujo
/// repositório mudou de nome ou de dono no GitHub), com o aviso `repo_moved`.
/// 1.37 (#127): `sensitive_paths` em `HubProject` e em
/// `hub.projects.update`, e `hub.prs.sensitive` (PRs que alteram caminhos
/// sensíveis, também na web).
/// 1.38 (#128): `hub.ideas.list|get|decide` (ideias das Discussions, também
/// na web), relidas no push `hub.proposals.changed`.
/// 1.39 (épico #460): projetos GitLab + GitLab (`tracker.kind = "gitlab"` em
/// `HubProject`, `hub.projects.add` e `hub.projects.update`), com
/// `hub.tracker.add_issue` e `hub.workitem.body` pelo ambiente de sync, e
/// `api_scope` na prontidão do GitLab.
pub const PROTOCOL_VERSION: &str = "1.39";

/// Push `hub.control_room.changed` (#354): os PRs/MRs abertos, os checks
/// ou uma execução de épico mudaram; a UI relê `hub.control_room.projects`.
#[derive(Debug, Clone, serde::Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ControlRoomChanged {
    /// Projeto que mudou; `None` = qualquer um (execução de épico, lote do
    /// ambiente).
    pub project_id: Option<i64>,
}

/// Nome do push da Sala de controle.
pub const CONTROL_ROOM_PUSH: &str = "hub.control_room.changed";

/// O push `hub.control_room.changed` pronto para o canal de eventos.
pub(crate) fn control_room_push(project_id: Option<i64>) -> Value {
    json!({ "event": CONTROL_ROOM_PUSH, "data": ControlRoomChanged { project_id } })
}

#[derive(Clone)]
pub struct HubState {
    pub hub: SharedHub,
    pub ui_token: Arc<str>,
    /// Push para as UIs conectadas: `{ "event": ..., "data": ... }`.
    pub events: broadcast::Sender<Value>,
    /// Sync com o GitHub (`github.*`); `None` = desativado.
    pub github: Option<Arc<github::HubGithub>>,
    /// Nome legível do hub (`name`).
    pub name: Arc<str>,
    /// Identidade do hub nos eventos que ele grava (`<config>/hub_id`).
    pub hub_id: Arc<str>,
    pub backups: Arc<backup::Backups>,
    /// Limiares de `hub.health.get` (`[health]`).
    pub health: Arc<ct_hub_store::HealthThresholds>,
    /// Intervalo do sync do GitHub, para o sinal `github_sem_sync`; `0` = desligado.
    pub gh_sync_interval_secs: u64,
    /// Store de secrets e variáveis (#164); `None` = não aberto (testes).
    pub secrets: Option<Arc<secrets::HubSecrets>>,
    /// Rotas da UI web (`[web]`); desligadas por padrão.
    pub web: web::WebOptions,
    /// Web Push da PWA (`[web.push]`, #203); `None` = desligada.
    pub push: Option<Arc<push::WebPush>>,
    /// Canais reversos abertos pelos ambientes (`/sync/channel`, #198).
    pub channels: Arc<channel::EnvChannels>,
    /// Atualização do hub pela UI (`hub.update.*`, #421); `None` = desativada.
    pub updates: Option<Arc<update::HubUpdates>>,
    /// Pasta dos docs dos projetos (`docs_dir`, #440); `None` = desligada.
    pub docs_dir: Option<Arc<str>>,
    /// Recursos da máquina do hub (`hub.resources.get`, #379); `None` =
    /// indisponível (testes).
    pub resources: Option<Arc<resources::HubResources>>,
    /// Hub de teste (`test_mode`, #176).
    pub test_mode: bool,
    /// Agendador do piloto automático (#183): o aviso de ciclo já e o
    /// último ciclo. O laço só sobe com [`autopilot::spawn`].
    pub autopilot: Arc<autopilot::Scheduler>,
    /// Motor da execução de épico (#298): o aviso de ciclo já e o último
    /// ciclo. O laço só sobe com [`epic_run::spawn`].
    pub epic_runs: Arc<epic_run::Engine>,
}

impl HubState {
    /// Estado mínimo: sem GitHub e sem snapshots.
    pub fn new(hub: SharedHub, ui_token: &str, name: &str, hub_id: &str) -> Self {
        let (events, _) = broadcast::channel(1024);
        let hub_clone = hub.clone();
        let events_clone = events.clone();
        HubState {
            hub,
            ui_token: ui_token.into(),
            events,
            github: None,
            name: name.into(),
            hub_id: hub_id.into(),
            backups: Arc::new(backup::Backups::disabled()),
            health: Arc::default(),
            gh_sync_interval_secs: 0,
            secrets: None,
            web: web::WebOptions::disabled(hub_clone, ui_token),
            push: None,
            channels: Arc::new(channel::EnvChannels::new(
                events_clone,
                channel::ChannelOptions::default(),
            )),
            updates: None,
            docs_dir: None,
            resources: None,
            test_mode: false,
            autopilot: Arc::default(),
            epic_runs: Arc::default(),
        }
    }
}

impl HubState {
    /// Avisa as UIs que a lista de propostas mudou (`hub.proposals.changed`).
    /// Sem UI conectada não há receptor: tudo bem.
    pub(crate) fn proposals_changed(&self) {
        let _ = self
            .events
            .send(json!({ "event": "hub.proposals.changed", "data": {} }));
        self.push_kick();
    }

    /// Pede ao motor de Web Push uma varredura já (proposta nova, sync).
    pub(crate) fn push_kick(&self) {
        if let Some(p) = &self.push {
            p.kick();
        }
    }

    /// Avisa as UIs que o piloto automático mudou (evento novo, pausa):
    /// `hub.autopilot.changed`, sem dados (a UI relê `hub.autopilot.status`).
    pub(crate) fn autopilot_changed(&self) {
        let _ = self
            .events
            .send(json!({ "event": "hub.autopilot.changed", "data": {} }));
    }

    /// Avisa as UIs que uma execução de épico mudou (`hub.epic_run.changed`,
    /// sem dados: a UI relê `hub.epic_run.status`).
    pub(crate) fn epic_runs_changed(&self) {
        let _ = self
            .events
            .send(json!({ "event": "hub.epic_run.changed", "data": {} }));
        self.control_room_changed(None);
    }

    /// Avisa as UIs que a Sala de controle tem o que reler
    /// (`hub.control_room.changed`, #354).
    pub(crate) fn control_room_changed(&self, project_id: Option<i64>) {
        let _ = self.events.send(control_room_push(project_id));
    }

    /// Avisa as UIs que regras do agente ou propostas de regras mudaram
    /// (`hub.rules.changed`, #357).
    pub(crate) fn rules_changed(&self) {
        let _ = self
            .events
            .send(json!({ "event": "hub.rules.changed", "data": {} }));
    }
}

pub fn router(state: HubState) -> Router {
    let web = state.web.enabled;
    let r = Router::new()
        .route("/healthz", get(healthz))
        .route("/ws", get(ws::upgrade))
        .route(
            "/sync/push",
            post(sync::push).layer(axum::extract::DefaultBodyLimit::max(
                ct_http::sync::SYNC_BODY_LIMIT,
            )),
        )
        .route("/sync/config", get(sync::config))
        .route("/sync/done", get(sync::done))
        .route(ct_http::sync::CHANNEL_PATH, get(channel::upgrade))
        .route("/sync/query/decisions", post(sync::query_decisions))
        .route("/agent/v1/overview", get(agent::overview))
        .route(
            "/agent/v1/projects/{owner}/{repo}",
            get(agent::project_tree),
        )
        .route(
            "/agent/v1/work-items/{owner}/{repo}/{number}",
            get(agent::work_item),
        )
        .route("/agent/v1/ranking", get(agent::ranking))
        .route("/agent/v1/health", get(agent::health))
        .route("/agent/v1/decisions", get(agent::decisions))
        .route(
            "/agent/v1/proposals",
            get(agent::list_proposals).post(agent::create_proposal),
        )
        .route(
            "/agent/v1/autopilot/dependencies",
            axum::routing::post(agent::set_dependencies),
        )
        .route(
            "/agent/v1/epic/plan",
            axum::routing::post(agent::set_epic_plan),
        )
        .route(
            "/agent/v1/epic/blocker",
            axum::routing::post(agent::report_epic_blocker),
        );
    // Desligada, `/`, `/assets/*` e `/web/*` caem no 404 padrão.
    let r = if web {
        r.route("/web/ws", get(web::upgrade))
            .route(
                "/web/login",
                post(web::login).layer(axum::extract::DefaultBodyLimit::max(web::LOGIN_BODY_LIMIT)),
            )
            .route("/web/logout", post(web::logout))
            .route("/web/me", get(web::me))
            .fallback(web::asset)
    } else {
        r
    };
    r.layer(axum::middleware::from_fn(cloudflare_only_web))
        .with_state(state)
}

/// Rotas que a Cloudflare não alcança: o app desktop e os ambientes usam o
/// Tailscale ou a LAN (spec da PWA §3.2, #252).
fn closed_to_cloudflare(path: &str) -> bool {
    path == "/ws"
        || ["/sync", "/agent/v1"]
            .iter()
            .any(|p| path == *p || path.starts_with(&format!("{p}/")))
}

/// Com `Cf-Connecting-IP` (veio pelo `cloudflared`), `/ws`, `/sync/*` e
/// `/agent/v1/*` respondem `404`, com ou sem `[web.cloudflare]`.
async fn cloudflare_only_web(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if req.headers().contains_key(web_auth::CF_CONNECTING_IP)
        && closed_to_cloudflare(req.uri().path())
    {
        tracing::warn!(
            "{} recusado: requisição vinda pela Cloudflare",
            req.uri().path()
        );
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    next.run(req).await
}

async fn healthz() -> impl IntoResponse {
    axum::Json(json!({
        "ok": true,
        "role": "hub",
        "version": ct_core::VERSION,
        "commit": ct_core::BUILD_COMMIT,
        "protocol": PROTOCOL_VERSION,
    }))
}
