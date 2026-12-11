//! O laço do motor de execução de épico (#298) no processo do hub, no
//! formato do agendador do piloto ([`crate::autopilot::runner`]): para cada
//! execução ativa, monta a fotografia ([`snapshot`]), decide
//! ([`super::plan::decide`]) e aplica as ações pelo canal reverso
//! ([`EnvPort`]), gravando os eventos da execução. Cuida também da sessão
//! de plano: inicia em `planejando`/`replanejando`, deixa-a aberta enquanto
//! o plano gravado espera aprovação, manda a ela o pedido de outro plano e
//! a encerra na aprovação (#442). Roda a cada minuto e quando chamado
//! ([`Engine::kick`]).
//!
//! Disparo manual: não depende do modo autônomo do projeto nem da política
//! de orçamento; da conta usa só a leitura do plano (janela esgotada) para
//! estacionar e retomar.

use super::plan::{self, Action, ItemSnap, SessionSnap, Snapshot};
use super::prompt::{self, PlanIssue, PlanVars};
use crate::autopilot::plan::{exhausted, Closing, ResumeVia, SendKind};
use crate::autopilot::runner::{env_protocol, EnvPort};
use crate::HubState;
use ct_core::{EpicDecisionOrigin, EpicNodeState, EpicRunStatus, PrState};
use ct_hub_store::{EpicNodePatch, EpicRun, EpicRunEvent, Hub, SharedHub};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

/// Intervalo do ciclo.
pub const TICK: Duration = Duration::from_secs(60);
const FIRST_TICK: Duration = Duration::from_secs(20);
/// Protocolo do ambiente com a sessão de plano (#299).
pub const PLAN_PROTOCOL: (u32, u32) = (2, 25);
/// Protocolo do ambiente com `epic_run` no `session.start` e o
/// `worktree.remove` (#298).
pub const RUN_PROTOCOL: (u32, u32) = (2, 26);
/// Protocolo do ambiente com `epic_run.prepare` e a recusa
/// `AGENT_TOKEN_MISSING` da sessão de plano (#341).
pub const PREPARE_PROTOCOL: (u32, u32) = (2, 29);
/// Protocolo do ambiente com a `wip` em dia com a base no
/// `epic_run.prepare` (`integrated`, `aligned`, #396).
pub const REFRESH_PROTOCOL: (u32, u32) = (2, 33);
/// Protocolo do ambiente que aceita texto no `session.continue` da sessão de
/// plano (#442): o pedido de outro plano vai à sessão viva.
pub const PLAN_CONTINUE_PROTOCOL: (u32, u32) = (2, 36);
/// Sessão de plano iniciada que o hub ainda não conhece conta como viva por
/// este tempo.
const PLAN_START_GRACE_MS: i64 = 10 * 60_000;

/// Texto do `session.resume` da sessão de plano interrompida (#341).
const PLAN_RESUME_PROMPT: &str =
    "Sessão de plano do Control Tower: o ambiente reiniciou. Continue o \
plano de onde parou e grave-o com epic_set_plan, sem perguntar.";

/// Texto do `session.resume` da sessão estacionada que encerrou.
const RESUME_PROMPT: &str =
    "Execução de épico do Control Tower: continue a sub-issue de onde parou, sem perguntar.";

/// Estado do laço no `HubState`.
#[derive(Debug, Default)]
pub struct Engine {
    kick: Notify,
    last_tick_at: AtomicI64,
}

impl Engine {
    /// Pede um ciclo já (execução nova, aprovação, retomada).
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    pub fn last_tick_at(&self) -> Option<i64> {
        Some(self.last_tick_at.load(Ordering::Relaxed)).filter(|t| *t > 0)
    }
}

/// Sobe o laço em segundo plano.
pub fn spawn(st: HubState) {
    tokio::spawn(async move {
        let port = crate::autopilot::runner::HubPort(st.clone());
        tokio::time::sleep(FIRST_TICK).await;
        loop {
            let now = ct_core::now_ms();
            match tick(&st.hub, &port, now).await {
                Ok(t) => {
                    if t.changed > 0 {
                        st.epic_runs_changed();
                    }
                    if t.decisions > 0 {
                        st.push_kick();
                    }
                }
                Err(e) => tracing::warn!("execução de épico: ciclo falhou: {e}"),
            }
            st.epic_runs.last_tick_at.store(now, Ordering::Relaxed);
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = st.epic_runs.kick.notified() => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    });
}

fn ledger_err(e: ct_ledger::LedgerError) -> String {
    e.to_string()
}

fn transient(code: i64) -> bool {
    code == ct_http::sync::CHANNEL_ENV_OFFLINE || code == ct_http::sync::CHANNEL_TIMEOUT
}

/// O que um ciclo mudou.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TickResult {
    /// Eventos gravados.
    pub changed: usize,
    /// Pedidos de decisão novos.
    pub decisions: usize,
}

/// O contexto de uma execução no ciclo.
struct RunCtx {
    run: EpicRun,
    project: ct_hub_store::HubProject,
    /// Branch de integração do épico (a do work item do épico).
    wip: Option<String>,
    epic_title: String,
}

/// Um ciclo de todas as execuções ativas. O erro de uma execução não para
/// as outras (#395): fica no log do motor da execução, com um evento
/// `cycle_failed` quando a mensagem muda e um `cycle_recovered` quando o
/// ciclo volta a passar.
pub async fn tick(hub: &SharedHub, port: &dyn EnvPort, now: i64) -> Result<TickResult, String> {
    let runs = hub.lock().active_epic_runs().map_err(ledger_err)?;
    let mut out = TickResult::default();
    let mut protocols: BTreeMap<String, Option<(u32, u32)>> = BTreeMap::new();
    for run in runs {
        let r = run_cycle(hub, port, run.clone(), &mut protocols, now).await;
        if let Err(e) = cycle_outcome(&hub.lock(), &run, r, now, &mut out) {
            tracing::warn!(
                "execução de épico {}/{}#{}: log do motor falhou: {e}",
                run.owner,
                run.repo,
                run.epic
            );
        }
    }
    Ok(out)
}

/// O ciclo de uma execução, com o protocolo do ambiente (lido uma vez por
/// ciclo e ambiente).
async fn run_cycle(
    hub: &SharedHub,
    port: &dyn EnvPort,
    run: EpicRun,
    protocols: &mut BTreeMap<String, Option<(u32, u32)>>,
    now: i64,
) -> Result<TickResult, String> {
    let Some(ctx) = run_ctx(&hub.lock(), run).map_err(ledger_err)? else {
        return Ok(TickResult::default());
    };
    let env = ctx.run.env_id.clone();
    let protocol = if port.online(&env) {
        match protocols.get(&env) {
            Some(p) => *p,
            None => {
                let p = env_protocol(port, &env).await;
                protocols.insert(env.clone(), p);
                p
            }
        }
    } else {
        None
    };
    tick_run(hub, port, &ctx, protocol, now).await
}

/// Soma o resultado do ciclo da execução e grava o log do motor: o erro
/// (sem repetir o evento enquanto a mensagem for a mesma) ou a volta.
fn cycle_outcome(
    h: &Hub,
    run: &EpicRun,
    r: Result<TickResult, String>,
    now: i64,
    out: &mut TickResult,
) -> ct_ledger::Result<()> {
    match r {
        Ok(r) => {
            out.changed += r.changed;
            out.decisions += r.decisions;
            if h.resolve_epic_run_log(run.id, now)? {
                h.add_epic_run_event(&ev(
                    run,
                    now,
                    "cycle_recovered",
                    None,
                    "o ciclo do motor voltou a passar".into(),
                ))?;
                out.changed += 1;
            }
        }
        Err(e) => {
            tracing::warn!(
                "execução de épico {}/{}#{}: ciclo falhou: {e}",
                run.owner,
                run.repo,
                run.epic
            );
            if h.note_epic_run_log(run.id, ct_hub_store::EpicRunLogLevel::Erro, &e, now)? {
                h.add_epic_run_event(&ev(
                    run,
                    now,
                    "cycle_failed",
                    None,
                    format!("o motor não consegue avançar: {e}"),
                ))?;
                out.changed += 1;
            }
        }
    }
    Ok(())
}

fn run_ctx(h: &Hub, run: EpicRun) -> ct_ledger::Result<Option<RunCtx>> {
    let Some(project) = h.find_project(&run.owner, &run.repo)? else {
        return Ok(None);
    };
    let wip = h
        .find_work_item(&run.owner, &run.repo, run.epic)?
        .and_then(|w| w.branch);
    let epic_title = h
        .list_issues(project.id)?
        .into_iter()
        .find(|i| i.gh_number == run.epic)
        .map(|i| i.title)
        .unwrap_or_default();
    Ok(Some(RunCtx {
        run,
        project,
        wip,
        epic_title,
    }))
}

/// Grava o evento, sem repetir o último igual (mesmo tipo, nó e texto).
fn record(h: &Hub, e: EpicRunEvent) -> ct_ledger::Result<bool> {
    let recent = h.epic_run_events_tail(e.run_id, 20)?;
    if recent
        .iter()
        .rev()
        .find(|x| x.kind == e.kind && x.number == e.number)
        .is_some_and(|x| x.message == e.message && x.reason == e.reason)
        && matches!(
            e.kind.as_str(),
            "start_failed" | "refused" | "continue_failed" | "plan_failed"
        )
    {
        return Ok(false);
    }
    h.add_epic_run_event(&e)?;
    Ok(true)
}

fn ev(run: &EpicRun, now: i64, kind: &str, number: Option<i64>, message: String) -> EpicRunEvent {
    EpicRunEvent {
        run_id: run.id,
        at: now,
        kind: kind.into(),
        number,
        message,
        ..Default::default()
    }
}

/// Fotografia da execução para a decisão; `None` = sem plano aprovado ou
/// sem a `wip`.
pub(crate) fn snapshot(
    h: &Hub,
    port: &dyn EnvPort,
    ctx: &RunCtxView,
    now: i64,
) -> ct_ledger::Result<Option<Snapshot>> {
    let run = ctx.run;
    let (Some(v), Some(wip)) = (run.plan_version, ctx.wip) else {
        return Ok(None);
    };
    let Some(plan) = h.epic_plan(run.id, v)? else {
        return Ok(None);
    };
    let p = ctx.project;
    let nodes = h.epic_nodes(run.id)?;
    // Sem os provisórios das propostas ainda sem issue (#444).
    let numbers: BTreeSet<i64> = plan
        .nodes
        .iter()
        .map(|n| n.number)
        .chain(nodes.iter().map(|n| n.number))
        .filter(|n| *n > 0)
        .collect();
    let issues: BTreeMap<i64, ct_ledger::IssueRow> = h
        .list_issues(p.id)?
        .into_iter()
        .map(|i| (i.gh_number, i))
        .collect();
    let closes: BTreeMap<i64, ct_hub_store::CloseState> = h
        .autopilot_close_states()?
        .into_iter()
        .map(|c| (c.work_item_id, c))
        .collect();
    let mut items = BTreeMap::new();
    for n in &numbers {
        let issue = issues.get(n);
        let wi = h.find_work_item(&run.owner, &run.repo, *n)?;
        let fingerprint = issue.and_then(|i| {
            ct_hub_store::epic_issue_fingerprint(
                &i.title,
                i.body_hash.as_deref(),
                wi.as_ref().and_then(|w| w.priority).map(|p| p.as_str()),
                &i.labels,
            )
        });
        let mut item = ItemSnap {
            title: issue.map(|i| i.title.clone()),
            fingerprint,
            ..Default::default()
        };
        if let Some(w) = &wi {
            let prs = h.prs_for_work_item(w.id)?;
            let merged = prs
                .iter()
                .find(|pr| pr.state == PrState::Merged && pr.base == wip);
            item.merged = merged.map(|pr| pr.number);
            item.merged_at = merged.map(|pr| pr.updated_at);
            if let Some(pr) = prs
                .into_iter()
                .find(|pr| pr.state == PrState::Open && pr.base == wip)
            {
                item.open = Some(Closing {
                    work_item_id: w.id,
                    integration: wip.to_string(),
                    checks: h.pr_checks(p.id, pr.number)?,
                    feedback: h.pr_feedback(p.id, pr.number)?,
                    state: closes.get(&w.id).cloned().unwrap_or_default(),
                    pr,
                });
            }
        }
        items.insert(*n, item);
    }
    let cited: BTreeSet<i64> = plan
        .edges
        .iter()
        .map(|e| e.blocker)
        .filter(|b| !numbers.contains(b))
        .collect();
    let external = h
        .autopilot_blocker_states(p.id, &p.base_branch, &cited)?
        .into_iter()
        .map(|(n, s)| (n, s == ct_hub_store::BlockerState::Ready))
        .collect();
    let mut sessions = BTreeMap::new();
    for id in nodes.iter().filter_map(|n| n.session_id.clone()) {
        if let Some(i) = h.epic_session_info(&id)? {
            let human_input_at = h.last_human_input(&id)?;
            let running_at = h.last_session_running(&id)?;
            // O pedido ao humano vale se nada veio depois dele (#341).
            let waiting = h.last_needs_human(&id)?.filter(|(at, _)| {
                i.state == ct_core::SessionState::Running && *at >= i.last_event_at - 1_000
            });
            sessions.insert(
                id,
                SessionSnap {
                    state: i.state,
                    idle_since: (i.state == ct_core::SessionState::Idle).then_some(i.idle_since),
                    human_input_at,
                    waiting,
                    running_at,
                    started_at: Some(i.started_at),
                },
            );
        }
    }
    let account = h
        .list_env_plans()?
        .into_iter()
        .find(|(env, _, _)| *env == run.env_id)
        .and_then(|(_, _, r)| r.account.map(|a| a.key));
    let exhausted = match account {
        Some(key) => exhausted(&crate::autopilot::account_plan(h, &key, now)?),
        None => None,
    };
    let settings = h.autopilot_settings()?;
    let pending: HashSet<_> = h
        .epic_decisions(run.id, true)?
        .into_iter()
        .map(|d| (d.number, d.origin))
        .collect();
    // Integração (#302): a sessão e o PR do épico (`wip` → base).
    let mut integration = plan::IntegrationSnap::default();
    if let Some(id) = &run.integration_session {
        if let Some(i) = h.epic_session_info(id)? {
            integration.session = Some(SessionSnap {
                state: i.state,
                idle_since: (i.state == ct_core::SessionState::Idle).then_some(i.idle_since),
                human_input_at: h.last_human_input(id)?,
                // O pedido ao humano vale se nada veio depois dele (#341, #400).
                waiting: h.last_needs_human(id)?.filter(|(at, _)| {
                    i.state == ct_core::SessionState::Running && *at >= i.last_event_at - 1_000
                }),
                running_at: None,
                started_at: Some(i.started_at),
            });
        }
    }
    if let Some(w) = h.find_work_item(&run.owner, &run.repo, run.epic)? {
        let prs: Vec<_> = h
            .prs_for_work_item(w.id)?
            .into_iter()
            .filter(|pr| pr.head == wip && pr.base == p.base_branch)
            .collect();
        // Só o PR desta execução (#396): o de uma execução anterior, já
        // mesclado quando ela nasceu, fica no piso.
        integration.merged = prs
            .iter()
            .filter(|pr| pr.state == PrState::Merged)
            .filter(|pr| run.integration_pr_floor.is_none_or(|f| pr.number > f))
            .map(|pr| pr.number)
            .max();
        if let Some(pr) = prs.into_iter().find(|pr| pr.state == PrState::Open) {
            integration.open = Some(Closing {
                work_item_id: w.id,
                integration: p.base_branch.clone(),
                checks: h.pr_checks(p.id, pr.number)?,
                feedback: h.pr_feedback(p.id, pr.number)?,
                state: closes.get(&w.id).cloned().unwrap_or_default(),
                pr,
            });
        }
    }
    let mut handback_at = BTreeMap::new();
    for n in &nodes {
        if let Some(at) = h.epic_node_event_at(run.id, n.number, "handback")? {
            handback_at.insert(n.number, at);
        }
    }
    // Retomadas automáticas da última hora, por nó (#341).
    let mut revivals = BTreeMap::new();
    for e in h.epic_run_events_tail(run.id, 500)? {
        if e.kind == "revived" && now - e.at < 3_600_000 {
            if let Some(n) = e.number {
                *revivals.entry(n).or_insert(0) += 1;
            }
        }
    }
    let decisions = h.epic_decisions(run.id, false)?;
    let stall_floor = stall_floor(&decisions);
    let proposal_floor = decisions
        .iter()
        .filter(|d| d.origin == EpicDecisionOrigin::PropostaFalhou)
        .filter_map(|d| d.answered_at)
        .max()
        .unwrap_or(0);
    // Espera externa (#441): o último evento da transição de cada nó.
    let mut external_waiting = BTreeSet::new();
    for n in &nodes {
        let wait = h.epic_node_event_at(run.id, n.number, "external_wait")?;
        let ready = h.epic_node_event_at(run.id, n.number, "external_ready")?;
        if wait.is_some_and(|w| ready.is_none_or(|r| w > r)) {
            external_waiting.insert(n.number);
        }
    }
    Ok(Some(Snapshot {
        outside: h.epic_outside_plan(run.id)?,
        proposal_floor,
        external_waiting,
        stall_floor,
        revivals,
        integration,
        handback_at,
        now,
        run: run.clone(),
        plan: Some(plan),
        nodes,
        wip: wip.to_string(),
        items,
        external,
        sessions,
        env_online: port.online(&run.env_id),
        exhausted,
        pending,
        max_ci_attempts: settings.max_ci_attempts,
        idle_timeout_min: settings.idle_timeout_min,
    }))
}

/// Visão emprestada do contexto, para a fotografia.
pub(crate) struct RunCtxView<'a> {
    pub run: &'a EpicRun,
    pub project: &'a ct_hub_store::HubProject,
    pub wip: Option<&'a str>,
}

/// O prompt da sessão de uma sub-issue.
fn node_prompt(ctx: &RunCtx, n: i64, title: &str, wip: &str) -> String {
    let p = &ctx.project;
    let r = p.item_ref(n);
    let epic = p.item_ref(ctx.run.epic);
    let closes = if r.contains('#') {
        format!("Closes #{n}")
    } else {
        r.clone()
    };
    format!(
        "Sessão da execução de épico do Control Tower: implemente a sub-issue {r} ({title}) do \
         épico {epic} ({etitle}) no repositório {owner}/{repo}. A branch de trabalho já saiu da \
         {wip}.\nAntes de começar, consulte decisões anteriores com `ledger_list_decisions`. \
         Registre toda decisão relevante com `ledger_record_decision`. Siga as regras do projeto \
         e do épico do system prompt.\nAo terminar, com os testes passando, abra o PR da sua \
         branch para {wip} (nunca para outra base), com a linha `{closes}` no corpo. Não mescle: \
         o hub acompanha o CI e pede o merge. Se o plano estiver errado (falta um pré-requisito, \
         o escopo não cabe), pare e explique.",
        etitle = ctx.epic_title,
        owner = p.gh_owner,
        repo = p.gh_repo,
    )
}

/// O prompt da sessão de integração (#302): as sub-issues mescladas e o
/// corpo do PR com um `Closes` por item.
fn integration_prompt(h: &Hub, ctx: &RunCtx, wip: &str) -> ct_ledger::Result<String> {
    let run = &ctx.run;
    let p = &ctx.project;
    let merged: Vec<i64> = h
        .epic_nodes(run.id)?
        .into_iter()
        .filter(|n| n.state == EpicNodeState::Mesclada)
        .map(|n| n.number)
        .collect();
    let mut closes: Vec<String> = merged
        .iter()
        .map(|n| prompt::closes_line(&p.item_ref(*n), *n))
        .collect();
    // A original dividida que saiu do plano (#444): as partes entregam o
    // escopo dela, e ela fecha com o épico. Com alguma parte ignorada, o
    // escopo não foi todo entregue, e ela fica aberta.
    if let Some(plan) = match run.plan_version {
        Some(v) => h.epic_plan(run.id, v)?,
        None => None,
    } {
        let parts = |f: i64| {
            plan.proposals
                .iter()
                .filter(move |x| x.kind == "dividir" && !x.keep_original && x.from == Some(f))
        };
        let divided: BTreeSet<i64> = plan
            .proposals
            .iter()
            .filter(|x| x.kind == "dividir" && !x.keep_original)
            .filter_map(|x| x.from)
            .filter(|f| parts(*f).all(|x| x.issue.is_some()))
            .filter(|f| !merged.contains(f) && !plan.nodes.iter().any(|n| n.number == *f))
            .collect();
        closes.extend(
            divided
                .iter()
                .map(|n| prompt::closes_line(&p.item_ref(*n), *n)),
        );
    }
    closes.push(prompt::closes_line(&p.item_ref(run.epic), run.epic));
    Ok(prompt::integration_prompt(&prompt::IntegrationVars {
        owner: run.owner.clone(),
        repo: run.repo.clone(),
        epic_ref: p.item_ref(run.epic),
        epic_title: ctx.epic_title.clone(),
        wip: wip.to_string(),
        base: p.base_branch.clone(),
        merged: merged.iter().map(|n| p.item_ref(*n)).collect(),
        closes,
        code_review: run.code_review,
    }))
}

/// Um ciclo de uma execução.
async fn tick_run(
    hub: &SharedHub,
    port: &dyn EnvPort,
    ctx: &RunCtx,
    protocol: Option<(u32, u32)>,
    now: i64,
) -> Result<TickResult, String> {
    let run = &ctx.run;
    let mut out = TickResult::default();
    let env = run.env_id.clone();
    let slug = |n: i64| format!("{}/{}#{n}", run.owner, run.repo);
    let rec = |e: EpicRunEvent, out: &mut TickResult| -> Result<(), String> {
        if record(&hub.lock(), e).map_err(ledger_err)? {
            out.changed += 1;
        }
        Ok(())
    };
    // Pedidos de sub-issues já mescladas: o merge os resolveu (#341).
    {
        let h = hub.lock();
        for d in h
            .resolve_merged_epic_decisions(run.id, now)
            .map_err(ledger_err)?
        {
            if record(
                &h,
                EpicRunEvent {
                    reason: Some(d.origin.as_str().into()),
                    ..ev(
                        run,
                        now,
                        "decided",
                        d.number,
                        format!(
                            "pedido {} ({}) encerrado pelo motor: a sub-issue foi mesclada",
                            d.id, d.origin
                        ),
                    )
                },
            )
            .map_err(ledger_err)?
            {
                out.changed += 1;
            }
        }
    }
    // Sem a `wip` no hub (#341), ou numa execução nova (#396), o ambiente a
    // prepara: publica no `origin` em dia com a base e registra no work
    // item do épico, sem sessão.
    let Some(wip) = wip_gate(hub, port, ctx, protocol, now, &mut out).await? else {
        return Ok(out);
    };

    // Sessão de plano.
    match run.status {
        EpicRunStatus::Planejando | EpicRunStatus::Replanejando => {
            plan_session(hub, port, ctx, &wip, protocol, now, &mut out).await?;
        }
        // O plano gravado espera aprovação (#442): a sessão que o montou fica
        // à disposição do desenvolvedor, sem aviso de parada nem encerramento.
        EpicRunStatus::AguardandoAprovacao => {}
        // Aprovado (a execução saiu da aprovação): a sessão de plano sai.
        _ => {
            if let Some(id) = run.plan_session.clone() {
                if port.online(&env) {
                    match port
                        .call(env.clone(), "session.kill", json!({ "session_id": id }))
                        .await
                    {
                        Err((c, _)) if transient(c) => {}
                        _ => {
                            hub.lock()
                                .set_epic_run_plan_session(run.id, None, now)
                                .map_err(ledger_err)?;
                            rec(
                                ev(
                                    run,
                                    now,
                                    "plan_session_ended",
                                    None,
                                    "plano aprovado: a sessão de plano foi encerrada".into(),
                                ),
                                &mut out,
                            )?;
                        }
                    }
                }
            }
        }
    }

    // Motor.
    let snap = {
        let h = hub.lock();
        snapshot(
            &h,
            port,
            &RunCtxView {
                run,
                project: &ctx.project,
                wip: Some(&wip),
            },
            now,
        )
        .map_err(ledger_err)?
    };
    let Some(snap) = snap else {
        return Ok(out);
    };
    let outcome = plan::decide(&snap);
    let run_ok = protocol.is_some_and(|p| p >= RUN_PROTOCOL);
    for a in outcome.actions {
        match a {
            Action::Status {
                to,
                reason,
                resume_at,
                message,
            } => {
                hub.lock()
                    .set_epic_run_status(run.id, to, reason.as_deref(), resume_at, now)
                    .map_err(ledger_err)?;
                rec(
                    EpicRunEvent {
                        reason: Some(to.as_str().into()),
                        ..ev(run, now, "status", None, message)
                    },
                    &mut out,
                )?;
            }
            Action::Reschedule { resume_at, message } => {
                hub.lock()
                    .set_epic_run_resume_at(run.id, resume_at, now)
                    .map_err(ledger_err)?;
                rec(ev(run, now, "rescheduled", None, message), &mut out)?;
            }
            Action::Node {
                number,
                to,
                pr,
                reason,
                message,
            } => {
                let h = hub.lock();
                h.set_epic_node_state(run.id, number, to, reason.as_deref(), now)
                    .map_err(ledger_err)?;
                if pr.is_some() {
                    h.update_epic_node(
                        run.id,
                        number,
                        &EpicNodePatch {
                            pr: Some(pr),
                            ..Default::default()
                        },
                        now,
                    )
                    .map_err(ledger_err)?;
                }
                drop(h);
                let kind = if to == EpicNodeState::Assumida {
                    "assumed"
                } else {
                    "node"
                };
                rec(
                    EpicRunEvent {
                        reason: Some(to.as_str().into()),
                        ..ev(run, now, kind, Some(number), message)
                    },
                    &mut out,
                )?;
            }
            Action::Start {
                number,
                title,
                model,
                effort,
                message,
            } => {
                if !run_ok {
                    rec(
                        EpicRunEvent {
                            reason: Some("env_outdated".into()),
                            ..ev(
                                run,
                                now,
                                "refused",
                                None,
                                format!(
                                    "o ambiente da execução é anterior ao protocolo {}.{}: \
                                     atualize-o para iniciar as sub-issues",
                                    RUN_PROTOCOL.0, RUN_PROTOCOL.1
                                ),
                            )
                        },
                        &mut out,
                    )?;
                    continue;
                }
                let params = json!({
                    "owner": run.owner,
                    "repo": run.repo,
                    "gh_number": number,
                    "kind": "issue",
                    "title": title,
                    "prompt": node_prompt(ctx, number, &title, &wip),
                    "model": model,
                    "effort": effort,
                    "epic_run": { "base": wip },
                });
                match port.call(env.clone(), "session.start", params).await {
                    Ok(v) => {
                        let h = hub.lock();
                        h.set_epic_node_state(run.id, number, EpicNodeState::EmExecucao, None, now)
                            .map_err(ledger_err)?;
                        h.update_epic_node(
                            run.id,
                            number,
                            &EpicNodePatch {
                                session_id: Some(
                                    v.get("id").and_then(Value::as_str).map(String::from),
                                ),
                                worktree: Some(
                                    v.get("cwd").and_then(Value::as_str).map(String::from),
                                ),
                                attempts: Some(0),
                                reason: Some(None),
                                ..Default::default()
                            },
                            now,
                        )
                        .map_err(ledger_err)?;
                        drop(h);
                        rec(ev(run, now, "started", Some(number), message), &mut out)?;
                    }
                    Err((c, _)) if transient(c) => {}
                    Err((_, m)) => rec(
                        ev(
                            run,
                            now,
                            "start_failed",
                            Some(number),
                            format!("{}: o início da sessão falhou: {m}", slug(number)),
                        ),
                        &mut out,
                    )?,
                }
            }
            Action::Revive {
                number,
                session_id,
                message,
            } => {
                let params = json!({ "session_id": session_id, "prompt": RESUME_PROMPT });
                match port.call(env.clone(), "session.resume", params).await {
                    Err((c, _)) if transient(c) => {}
                    Ok(v) => {
                        set_node_session(hub, run, number, &v, now)?;
                        rec(ev(run, now, "revived", Some(number), message), &mut out)?;
                    }
                    // Sem como retomar (transcript perdido, worktree sumido):
                    // o desenvolvedor decide.
                    Err((_, m)) => {
                        let text = format!(
                            "{}: a sessão foi interrompida e a retomada falhou ({m}). Assumir, \
                             reiniciar a sessão ou replanejar?",
                            slug(number)
                        );
                        let h = hub.lock();
                        let fresh = !h
                            .epic_decisions(run.id, true)
                            .map_err(ledger_err)?
                            .iter()
                            .any(|d| d.number == Some(number));
                        h.add_epic_decision(
                            run.id,
                            Some(number),
                            EpicDecisionOrigin::SemProgresso,
                            &text,
                            now,
                        )
                        .map_err(ledger_err)?;
                        if h.epic_node(run.id, number)
                            .map_err(ledger_err)?
                            .is_some_and(|x| x.state.can_transition(EpicNodeState::Bloqueada))
                        {
                            h.set_epic_node_state(
                                run.id,
                                number,
                                EpicNodeState::Bloqueada,
                                Some(EpicDecisionOrigin::SemProgresso.as_str()),
                                now,
                            )
                            .map_err(ledger_err)?;
                        }
                        drop(h);
                        if fresh {
                            out.decisions += 1;
                            rec(
                                EpicRunEvent {
                                    reason: Some(EpicDecisionOrigin::SemProgresso.as_str().into()),
                                    ..ev(run, now, "decision_requested", Some(number), text)
                                },
                                &mut out,
                            )?;
                        }
                    }
                }
            }
            Action::Unpark {
                number,
                session_id,
                via,
                message,
            } => {
                let (method, params) = match via {
                    ResumeVia::Continue => {
                        ("session.continue", json!({ "session_id": session_id }))
                    }
                    ResumeVia::Resume => (
                        "session.resume",
                        json!({ "session_id": session_id, "prompt": RESUME_PROMPT }),
                    ),
                };
                match port.call(env.clone(), method, params).await {
                    Err((c, _)) if transient(c) => continue,
                    // A retomada é outra sessão (#341): o nó segue nela.
                    Ok(v) => {
                        if via == ResumeVia::Resume {
                            set_node_session(hub, run, number, &v, now)?;
                        }
                    }
                    Err((_, m)) => {
                        rec(
                            ev(
                                run,
                                now,
                                "continue_failed",
                                Some(number),
                                format!("{}: a retomada falhou ({method}): {m}", slug(number)),
                            ),
                            &mut out,
                        )?;
                    }
                }
                hub.lock()
                    .restore_epic_node(run.id, number, now)
                    .map_err(ledger_err)?;
                rec(ev(run, now, "resumed", Some(number), message), &mut out)?;
            }
            Action::Send {
                number,
                session_id,
                kind,
                close,
                text,
                message,
            } => {
                let (kind_ev, reason) = match kind {
                    SendKind::Feedback(r) => ("feedback_sent", r),
                    SendKind::Merge => ("merge_requested", crate::autopilot::plan::MERGE_GREEN),
                };
                match port
                    .call(
                        env.clone(),
                        "session.continue",
                        json!({ "session_id": session_id, "text": text }),
                    )
                    .await
                {
                    Ok(_) => {
                        let h = hub.lock();
                        h.save_autopilot_close(&close, now).map_err(ledger_err)?;
                        h.update_epic_node(
                            run.id,
                            number,
                            &EpicNodePatch {
                                attempts: Some(close.attempts),
                                ..Default::default()
                            },
                            now,
                        )
                        .map_err(ledger_err)?;
                        drop(h);
                        rec(
                            EpicRunEvent {
                                reason: Some(reason.into()),
                                ..ev(run, now, kind_ev, Some(number), message)
                            },
                            &mut out,
                        )?;
                    }
                    Err((c, _)) if transient(c) => {}
                    Err((_, m)) => rec(
                        ev(
                            run,
                            now,
                            "continue_failed",
                            Some(number),
                            format!("{}: o envio ao agente falhou: {m}", slug(number)),
                        ),
                        &mut out,
                    )?,
                }
            }
            Action::Track { close, .. } => {
                hub.lock()
                    .save_autopilot_close(&close, now)
                    .map_err(ledger_err)?;
            }
            Action::ExternalWait {
                number,
                waiting,
                message,
                ..
            } => {
                let kind = if waiting {
                    "external_wait"
                } else {
                    "external_ready"
                };
                rec(ev(run, now, kind, Some(number), message), &mut out)?;
            }
            Action::MigrateFingerprint {
                number,
                fingerprint,
                message,
            } => {
                hub.lock()
                    .set_epic_plan_fingerprint(run.id, number, &fingerprint)
                    .map_err(ledger_err)?;
                rec(
                    ev(run, now, "fingerprint_migrated", Some(number), message),
                    &mut out,
                )?;
            }
            Action::Rebase {
                number,
                session_id,
                head,
                text,
                message,
            } => {
                let mut sent_at = None;
                if let Some(id) = session_id {
                    match port
                        .call(
                            env.clone(),
                            "session.continue",
                            json!({ "session_id": id, "text": text }),
                        )
                        .await
                    {
                        Ok(_) => sent_at = Some(now),
                        Err((c, _)) if transient(c) => continue,
                        Err((_, m)) => {
                            rec(
                                ev(
                                    run,
                                    now,
                                    "continue_failed",
                                    Some(number),
                                    format!("{}: o pedido de rebase falhou: {m}", slug(number)),
                                ),
                                &mut out,
                            )?;
                            continue;
                        }
                    }
                }
                hub.lock()
                    .update_epic_node(
                        run.id,
                        number,
                        &EpicNodePatch {
                            rebase_head: Some(Some(head)),
                            rebase_at: Some(sent_at),
                            ..Default::default()
                        },
                        now,
                    )
                    .map_err(ledger_err)?;
                rec(
                    ev(run, now, "rebase_requested", Some(number), message),
                    &mut out,
                )?;
            }
            Action::RebaseDone { number } => {
                hub.lock()
                    .update_epic_node(
                        run.id,
                        number,
                        &EpicNodePatch {
                            rebase_head: Some(None),
                            rebase_at: Some(None),
                            ..Default::default()
                        },
                        now,
                    )
                    .map_err(ledger_err)?;
            }
            Action::End {
                number,
                session_id,
                message,
            } => match port
                .call(
                    env.clone(),
                    "session.kill",
                    json!({ "session_id": session_id }),
                )
                .await
            {
                Err((c, _)) if transient(c) => {}
                _ => rec(ev(run, now, "ended", Some(number), message), &mut out)?,
            },
            Action::RemoveWorktree {
                number,
                worktree,
                message: _,
            } => {
                if !run_ok {
                    continue;
                }
                let r = port
                    .call(
                        env.clone(),
                        "worktree.remove",
                        json!({ "owner": run.owner, "repo": run.repo, "gh_number": number }),
                    )
                    .await;
                let (kind, reason, msg) = match r {
                    Err((c, _)) if transient(c) => continue,
                    Ok(v) if v.get("removed").and_then(Value::as_bool) == Some(true) => (
                        "worktree_removed",
                        None,
                        format!("{}: worktree {worktree} removido", slug(number)),
                    ),
                    Ok(v) => {
                        let why = v
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("motivo desconhecido")
                            .to_string();
                        (
                            "worktree_kept",
                            Some(format!("worktree mantido: {why}")),
                            format!("{}: o worktree {worktree} ficou: {why}", slug(number)),
                        )
                    }
                    Err((_, m)) => (
                        "worktree_kept",
                        Some(format!("worktree mantido: {m}")),
                        format!("{}: a remoção do worktree falhou: {m}", slug(number)),
                    ),
                };
                // Uma vez: com qualquer resultado, o nó fica sem worktree e o
                // motivo do bloqueio aparece nele.
                hub.lock()
                    .update_epic_node(
                        run.id,
                        number,
                        &EpicNodePatch {
                            worktree: Some(None),
                            reason: reason.map(Some),
                            ..Default::default()
                        },
                        now,
                    )
                    .map_err(ledger_err)?;
                rec(ev(run, now, kind, Some(number), msg), &mut out)?;
            }
            Action::StartIntegration { message } => {
                if !run_ok {
                    continue;
                }
                let prompt = integration_prompt(&hub.lock(), ctx, &wip).map_err(ledger_err)?;
                let params = json!({
                    "owner": run.owner,
                    "repo": run.repo,
                    "gh_number": run.epic,
                    "kind": "epic",
                    "title": ctx.epic_title,
                    "prompt": prompt,
                    "model": run.plan_model.as_deref().unwrap_or(prompt::PLAN_MODEL_DEFAULT),
                    "effort": run.plan_effort.as_deref().unwrap_or(prompt::PLAN_EFFORT_DEFAULT),
                    "epic_run": { "base": wip },
                });
                match port.call(env.clone(), "session.start", params).await {
                    Ok(v) => {
                        let id = v.get("id").and_then(Value::as_str).map(String::from);
                        hub.lock()
                            .set_epic_run_integration_session(run.id, id.as_deref(), now)
                            .map_err(ledger_err)?;
                        rec(ev(run, now, "integration_started", None, message), &mut out)?;
                    }
                    Err((c, _)) if transient(c) => {}
                    Err((_, m)) => rec(
                        ev(
                            run,
                            now,
                            "start_failed",
                            None,
                            format!("o início da sessão de integração falhou: {m}"),
                        ),
                        &mut out,
                    )?,
                }
            }
            Action::ClearIntegration { message } => {
                hub.lock()
                    .set_epic_run_integration_session(run.id, None, now)
                    .map_err(ledger_err)?;
                rec(ev(run, now, "integration_failed", None, message), &mut out)?;
            }
            Action::EndIntegration {
                session_id,
                message,
            } => {
                if let Err((c, _)) = port
                    .call(
                        env.clone(),
                        "session.kill",
                        json!({ "session_id": session_id }),
                    )
                    .await
                {
                    if transient(c) {
                        continue;
                    }
                }
                hub.lock()
                    .set_epic_run_integration_session(run.id, None, now)
                    .map_err(ledger_err)?;
                rec(ev(run, now, "integration_ended", None, message), &mut out)?;
            }
            Action::IntegrationSend {
                session_id,
                close,
                text,
                message,
            } => match port
                .call(
                    env.clone(),
                    "session.continue",
                    json!({ "session_id": session_id, "text": text }),
                )
                .await
            {
                Ok(_) => {
                    hub.lock()
                        .save_autopilot_close(&close, now)
                        .map_err(ledger_err)?;
                    rec(ev(run, now, "feedback_sent", None, message), &mut out)?;
                }
                Err((c, _)) if transient(c) => {}
                Err((_, m)) => rec(
                    ev(
                        run,
                        now,
                        "continue_failed",
                        None,
                        format!("o envio à sessão de integração falhou: {m}"),
                    ),
                    &mut out,
                )?,
            },
            Action::Resolve {
                number,
                origin,
                message,
            } => {
                let d = hub
                    .lock()
                    .resolve_pending_epic_decision(run.id, number, origin, now)
                    .map_err(ledger_err)?;
                if let Some(d) = d {
                    rec(
                        EpicRunEvent {
                            reason: Some(origin.as_str().into()),
                            ..ev(
                                run,
                                now,
                                "decided",
                                number,
                                format!(
                                    "pedido {} ({origin}) encerrado pelo motor: {message}",
                                    d.id
                                ),
                            )
                        },
                        &mut out,
                    )?;
                }
            }
            Action::Ask {
                number,
                origin,
                block,
                text,
            } => {
                let h = hub.lock();
                let before = h.epic_decisions(run.id, true).map_err(ledger_err)?.len();
                let d = h
                    .add_epic_decision(run.id, number, origin, &text, now)
                    .map_err(ledger_err)?;
                let fresh = h.epic_decisions(run.id, true).map_err(ledger_err)?.len() > before;
                if let (true, Some(n)) = (block, number) {
                    if h.epic_node(run.id, n)
                        .map_err(ledger_err)?
                        .is_some_and(|x| x.state.can_transition(EpicNodeState::Bloqueada))
                    {
                        h.set_epic_node_state(
                            run.id,
                            n,
                            EpicNodeState::Bloqueada,
                            Some(origin.as_str()),
                            now,
                        )
                        .map_err(ledger_err)?;
                    }
                }
                drop(h);
                if fresh {
                    out.decisions += 1;
                    rec(
                        EpicRunEvent {
                            reason: Some(origin.as_str().into()),
                            ..ev(run, now, "decision_requested", number, d.text)
                        },
                        &mut out,
                    )?;
                }
            }
        }
    }
    Ok(out)
}

/// O nó passa à sessão devolvida pelo `session.resume` (outro id; a antiga
/// fica arquivada no ambiente).
fn set_node_session(
    hub: &SharedHub,
    run: &EpicRun,
    number: i64,
    v: &Value,
    now: i64,
) -> Result<(), String> {
    let Some(id) = v.get("id").and_then(Value::as_str) else {
        return Ok(());
    };
    hub.lock()
        .update_epic_node(
            run.id,
            number,
            &EpicNodePatch {
                session_id: Some(Some(id.to_string())),
                ..Default::default()
            },
            now,
        )
        .map_err(ledger_err)?;
    Ok(())
}

/// Quando o desenvolvedor respondeu o último pedido `sem_progresso` da
/// execução inteira (sem sub-issue; #400). 0 = nunca.
fn stall_floor(decisions: &[ct_hub_store::EpicDecision]) -> i64 {
    decisions
        .iter()
        .filter(|d| d.number.is_none() && d.origin == EpicDecisionOrigin::SemProgresso)
        .filter_map(|d| d.answered_at)
        .max()
        .unwrap_or(0)
}

/// Sessões de plano seguidas que terminam sem plano antes do pedido de
/// decisão `plano_falhou` (#341).
pub const PLAN_MAX_ATTEMPTS: usize = 2;

/// Sessões de plano iniciadas desde o último marco da execução (o disparo,
/// uma decisão respondida, o plano gravado, a aprovação ou o pedido de
/// replanejamento): as tentativas seguidas sem plano.
fn plan_attempts(h: &Hub, run_id: i64) -> ct_ledger::Result<usize> {
    let mut n = 0;
    for e in h.epic_run_events_tail(run_id, 200)?.iter().rev() {
        match e.kind.as_str() {
            // A sessão reaproveitada para outro plano (#442) também é uma
            // tentativa.
            "plan_started" | "plan_replan_sent" => n += 1,
            "created" | "decided" | "plan_saved" | "plan_approved" | "replan_requested" => break,
            _ => {}
        }
    }
    Ok(n)
}

/// O pedido de outro plano que a sessão de plano ainda não recebeu (#442):
/// o último marco entre o pedido (`replan_requested`), o início de uma
/// sessão (`plan_started`) e o envio à sessão viva (`plan_replan_sent`) é
/// um pedido. Devolve o motivo (vazio = não informado).
fn replan_pending(h: &Hub, run_id: i64) -> ct_ledger::Result<Option<String>> {
    for e in h.epic_run_events_tail(run_id, 200)?.iter().rev() {
        match e.kind.as_str() {
            "replan_requested" => {
                let reason = e
                    .message
                    .strip_prefix("outro plano pedido")
                    .map(|r| r.trim_start_matches(':').trim())
                    .unwrap_or("");
                return Ok(Some(reason.to_string()));
            }
            "plan_started" | "plan_replan_sent" => return Ok(None),
            _ => {}
        }
    }
    Ok(None)
}

/// Quando o pedido de outro plano foi mandado à sessão de plano viva pela
/// última vez (#442): os prazos de parada contam daí, não do início da
/// sessão.
fn last_replan_sent(h: &Hub, run_id: i64) -> ct_ledger::Result<i64> {
    Ok(h.epic_run_events_tail(run_id, 200)?
        .iter()
        .rev()
        .find(|e| e.kind == "plan_replan_sent")
        .map_or(0, |e| e.at))
}

/// Encerra a sessão de plano para trocá-la por outra (#442): mata a sessão
/// (se ainda estiver no ar), tira-a da execução e grava `plan_session_ended`.
async fn swap_plan_session(
    hub: &SharedHub,
    port: &dyn EnvPort,
    run: &EpicRun,
    id: &str,
    message: String,
    now: i64,
    out: &mut TickResult,
) -> Result<(), String> {
    if port.online(&run.env_id) {
        let _ = port
            .call(
                run.env_id.clone(),
                "session.kill",
                json!({ "session_id": id }),
            )
            .await;
    }
    let h = hub.lock();
    h.set_epic_run_plan_session(run.id, None, now)
        .map_err(ledger_err)?;
    if record(&h, ev(run, now, "plan_session_ended", None, message)).map_err(ledger_err)? {
        out.changed += 1;
    }
    Ok(())
}

/// Manda o pedido de outro plano à sessão de plano viva (#442). `true` =
/// enviado (ou à espera do ambiente): a sessão segue. `false` = a sessão foi
/// trocada (ambiente sem o envio ou envio recusado): o hub inicia outra.
async fn send_replan(
    hub: &SharedHub,
    port: &dyn EnvPort,
    ctx: &RunCtx,
    reason: &str,
    protocol: Option<(u32, u32)>,
    now: i64,
    out: &mut TickResult,
) -> Result<bool, String> {
    let run = &ctx.run;
    let Some(id) = run.plan_session.as_deref() else {
        return Ok(false);
    };
    if !port.online(&run.env_id) {
        return Ok(true);
    }
    if !protocol.is_some_and(|p| p >= PLAN_CONTINUE_PROTOCOL) {
        swap_plan_session(
            hub,
            port,
            run,
            id,
            format!(
                "outro plano pedido: o ambiente é anterior ao protocolo {}.{}, que manda o \
                 pedido à sessão viva; a sessão de plano foi encerrada e o hub inicia outra",
                PLAN_CONTINUE_PROTOCOL.0, PLAN_CONTINUE_PROTOCOL.1
            ),
            now,
            out,
        )
        .await?;
        return Ok(false);
    }
    let text = prompt::replan_request(&ctx.project.item_ref(run.epic), reason);
    match port
        .call(
            run.env_id.clone(),
            "session.continue",
            json!({ "session_id": id, "text": text }),
        )
        .await
    {
        Ok(_) => {
            if record(
                &hub.lock(),
                ev(
                    run,
                    now,
                    "plan_replan_sent",
                    None,
                    "pedido de outro plano enviado à sessão de plano".into(),
                ),
            )
            .map_err(ledger_err)?
            {
                out.changed += 1;
            }
            Ok(true)
        }
        Err((c, _)) if transient(c) => Ok(true),
        Err((_, m)) => {
            swap_plan_session(
                hub,
                port,
                run,
                id,
                format!(
                    "outro plano pedido: o envio à sessão de plano falhou ({m}); ela foi \
                     encerrada e o hub inicia outra"
                ),
                now,
                out,
            )
            .await?;
            Ok(false)
        }
    }
}

/// Abre o pedido `plano_falhou` (da execução, sem sub-issue) com o evento.
fn ask_plan_decision(
    h: &Hub,
    run: &EpicRun,
    now: i64,
    text: String,
    out: &mut TickResult,
) -> ct_ledger::Result<()> {
    let pending = h
        .epic_decisions(run.id, true)?
        .iter()
        .any(|d| d.origin == EpicDecisionOrigin::PlanoFalhou);
    if pending {
        return Ok(());
    }
    let d = h.add_epic_decision(run.id, None, EpicDecisionOrigin::PlanoFalhou, &text, now)?;
    h.add_epic_run_event(&EpicRunEvent {
        reason: Some(EpicDecisionOrigin::PlanoFalhou.as_str().into()),
        ..ev(
            run,
            now,
            "decision_requested",
            None,
            format!("pedido {}: {text}", d.id),
        )
    })?;
    out.changed += 1;
    out.decisions += 1;
    Ok(())
}

/// A `wip` com que o ciclo segue; `None` = ainda não.
///
/// Sem a `wip` no hub, o ambiente a prepara (#341). Com ela, a execução
/// nova (`planejando`, sem `wip_ready`) também passa pela preparação num
/// ambiente com [`REFRESH_PROTOCOL`] (#396): a `wip` da execução anterior
/// pode ter sido apagada depois do merge do épico ou ter ficado atrás da
/// base. O conflito com a base vira o pedido `wip_conflito`, que segura o
/// plano até a resposta: `conferir_de_novo` prepara outra vez, `seguir`
/// libera a `wip` como está.
async fn wip_gate(
    hub: &SharedHub,
    port: &dyn EnvPort,
    ctx: &RunCtx,
    protocol: Option<(u32, u32)>,
    now: i64,
    out: &mut TickResult,
) -> Result<Option<String>, String> {
    let run = &ctx.run;
    let Some(wip) = ctx.wip.clone() else {
        return prepare_wip(hub, port, ctx, protocol, now, out).await;
    };
    if run.status != EpicRunStatus::Planejando || !protocol.is_some_and(|p| p >= REFRESH_PROTOCOL) {
        return Ok(Some(wip));
    }
    {
        let h = hub.lock();
        if h.epic_run_event_at(run.id, "wip_ready")
            .map_err(ledger_err)?
            .is_some()
        {
            return Ok(Some(wip));
        }
        let last = h
            .epic_decisions(run.id, false)
            .map_err(ledger_err)?
            .into_iter()
            .rfind(|d| d.origin == EpicDecisionOrigin::WipConflito);
        if let Some(d) = last {
            match d.answer.as_deref() {
                None => return Ok(None),
                Some("seguir") => {
                    if record(
                        &h,
                        ev(
                            run,
                            now,
                            "wip_ready",
                            None,
                            format!(
                                "branch de integração {wip} mantida atrás da {} (pedido {}:                                  seguir); a integração resolve o conflito",
                                ctx.project.base_branch, d.id
                            ),
                        ),
                    )
                    .map_err(ledger_err)?
                    {
                        out.changed += 1;
                    }
                    return Ok(Some(wip));
                }
                _ => {}
            }
        }
    }
    prepare_wip(hub, port, ctx, protocol, now, out).await
}

/// O PR `wip → base` do épico já foi mesclado (no espelho): a `wip` que
/// sobrou no clone é da execução anterior (#396).
fn wip_integrated(h: &Hub, ctx: &RunCtx) -> ct_ledger::Result<bool> {
    let run = &ctx.run;
    let (Some(wip), Some(w)) = (
        ctx.wip.as_deref(),
        h.find_work_item(&run.owner, &run.repo, run.epic)?,
    ) else {
        return Ok(false);
    };
    Ok(h.prs_for_work_item(w.id)?.iter().any(|pr| {
        pr.state == PrState::Merged && pr.head == wip && pr.base == ctx.project.base_branch
    }))
}

/// Pede ao ambiente da execução a branch de integração do épico (#341):
/// `epic_run.prepare` a publica no `origin` (a do clone sobe; sem nenhuma,
/// nasce da base; desde o [`REFRESH_PROTOCOL`], a que está lá recebe a base
/// e a apagada depois do merge do épico nasce de novo, #396) e a registra no
/// work item do épico. O hub grava a mesma no espelho para seguir no mesmo
/// ciclo. `None` = ainda sem `wip` (ambiente fora do ar ou desatualizado, a
/// preparação falhou, com o evento, ou a `wip` conflita com a base, com o
/// pedido `wip_conflito`).
async fn prepare_wip(
    hub: &SharedHub,
    port: &dyn EnvPort,
    ctx: &RunCtx,
    protocol: Option<(u32, u32)>,
    now: i64,
    out: &mut TickResult,
) -> Result<Option<String>, String> {
    let run = &ctx.run;
    if !port.online(&run.env_id) {
        return Ok(None);
    }
    let refused = |message: String, out: &mut TickResult| -> Result<(), String> {
        if record(
            &hub.lock(),
            EpicRunEvent {
                reason: Some("sem_wip".into()),
                ..ev(run, now, "refused", None, message)
            },
        )
        .map_err(ledger_err)?
        {
            out.changed += 1;
        }
        Ok(())
    };
    if !protocol.is_some_and(|p| p >= PREPARE_PROTOCOL) {
        refused(
            format!(
                "o ambiente da execução é anterior ao protocolo {}.{}: atualize-o para o motor \
                 criar a branch de integração do épico",
                PREPARE_PROTOCOL.0, PREPARE_PROTOCOL.1
            ),
            out,
        )?;
        return Ok(None);
    }
    let integrated = wip_integrated(&hub.lock(), ctx).map_err(ledger_err)?;
    let params = json!({
        "owner": run.owner,
        "repo": run.repo,
        "epic": run.epic,
        "title": ctx.epic_title,
        "integrated": integrated,
    });
    match port
        .call(run.env_id.clone(), "epic_run.prepare", params)
        .await
    {
        Ok(v) => {
            let Some(branch) = v
                .get("branch")
                .and_then(Value::as_str)
                .filter(|b| !b.is_empty())
            else {
                refused(
                    "o ambiente não devolveu a branch de integração do épico".into(),
                    out,
                )?;
                return Ok(None);
            };
            let base = &ctx.project.base_branch;
            let mut how = match v.get("published").and_then(Value::as_str) {
                Some("base") => format!("criada a partir da {base}"),
                Some("recreated") => format!(
                    "criada de novo a partir da {base}: a anterior não estava mais no origin,                      apagada depois do merge do épico"
                ),
                Some("local") => "enviada do clone do ambiente".into(),
                _ => "já estava no origin".into(),
            };
            if v.get("aligned").and_then(Value::as_str) == Some("updated") {
                how.push_str(&format!("; a {base} foi trazida para ela"));
            }
            let h = hub.lock();
            let wip = h
                .set_work_item_branch_if_missing(&run.owner, &run.repo, run.epic, branch)
                .map_err(ledger_err)?
                .unwrap_or_else(|| branch.to_string());
            if v.get("aligned").and_then(Value::as_str) == Some("conflict") {
                let files: Vec<&str> = v
                    .get("conflict_files")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let pending = h
                    .epic_decisions(run.id, true)
                    .map_err(ledger_err)?
                    .iter()
                    .any(|d| d.origin == EpicDecisionOrigin::WipConflito);
                if !pending {
                    let text = format!(
                        "a branch de integração {wip} está atrás da {base} e o merge da base                          conflita ({}). Traga a {base} para a {wip} resolvendo o conflito e                          confira de novo, ou siga com ela como está.",
                        if files.is_empty() {
                            "sem a lista de arquivos".to_string()
                        } else {
                            files.join(", ")
                        }
                    );
                    let d = h
                        .add_epic_decision(
                            run.id,
                            None,
                            EpicDecisionOrigin::WipConflito,
                            &text,
                            now,
                        )
                        .map_err(ledger_err)?;
                    h.add_epic_run_event(&EpicRunEvent {
                        reason: Some(EpicDecisionOrigin::WipConflito.as_str().into()),
                        ..ev(
                            run,
                            now,
                            "decision_requested",
                            None,
                            format!("pedido {}: {text}", d.id),
                        )
                    })
                    .map_err(ledger_err)?;
                    out.changed += 1;
                    out.decisions += 1;
                }
                return Ok(None);
            }
            if record(
                &h,
                ev(
                    run,
                    now,
                    "wip_ready",
                    None,
                    format!("branch de integração {wip} pronta ({how})"),
                ),
            )
            .map_err(ledger_err)?
            {
                out.changed += 1;
            }
            Ok(Some(wip))
        }
        Err((c, _)) if transient(c) => Ok(None),
        Err((_, m)) => {
            refused(
                format!("a preparação da branch de integração do épico falhou: {m}"),
                out,
            )?;
            Ok(None)
        }
    }
}

/// A sessão de plano viva parada sem avisar (#400): esperando uma resposta
/// do humano, ociosa sem gravar o plano ou além do teto de duração. Abre o
/// pedido `sem_progresso` da execução (assumir ou reiniciar a sessão;
/// cancelar é a ação da execução).
fn stalled_plan_session(
    hub: &SharedHub,
    run: &EpicRun,
    id: &str,
    info: Option<&ct_hub_store::EpicSessionInfo>,
    now: i64,
    out: &mut TickResult,
) -> Result<(), String> {
    let Some(i) = info else {
        return Ok(());
    };
    let h = hub.lock();
    let decisions = h.epic_decisions(run.id, false).map_err(ledger_err)?;
    if decisions.iter().any(|d| {
        d.answer.is_none() && d.number.is_none() && d.origin == EpicDecisionOrigin::SemProgresso
    }) {
        return Ok(());
    }
    let snap = super::plan::SessionSnap {
        state: i.state,
        idle_since: (i.state == ct_core::SessionState::Idle).then_some(i.idle_since),
        human_input_at: h.last_human_input(id).map_err(ledger_err)?,
        // O pedido ao humano vale se nada veio depois dele (#341).
        waiting: h
            .last_needs_human(id)
            .map_err(ledger_err)?
            .filter(|(at, _)| {
                i.state == ct_core::SessionState::Running && *at >= i.last_event_at - 1_000
            }),
        running_at: None,
        started_at: Some(i.started_at),
    };
    let label = format!("{}/{}#{}", run.owner, run.repo, run.epic);
    // A sessão reaproveitada para outro plano (#442) conta do pedido.
    let floor = stall_floor(&decisions).max(last_replan_sent(&h, run.id).map_err(ledger_err)?);
    let Some(text) = super::plan::run_session_stall(
        now,
        &snap,
        &format!("{label} (sessão de plano)"),
        floor,
        true,
        Some(super::plan::PLAN_SESSION_MAX_MS),
    ) else {
        return Ok(());
    };
    let d = h
        .add_epic_decision(run.id, None, EpicDecisionOrigin::SemProgresso, &text, now)
        .map_err(ledger_err)?;
    h.add_epic_run_event(&EpicRunEvent {
        reason: Some(EpicDecisionOrigin::SemProgresso.as_str().into()),
        ..ev(
            run,
            now,
            "decision_requested",
            None,
            format!("pedido {}: {text}", d.id),
        )
    })
    .map_err(ledger_err)?;
    out.changed += 1;
    out.decisions += 1;
    Ok(())
}

/// A sessão de plano que não está viva, sem pedido de outro plano: a
/// interrompida (ambiente reiniciado) é retomada; a encerrada sai da execução
/// e conta como tentativa sem plano (#341).
async fn dead_plan_session(
    hub: &SharedHub,
    port: &dyn EnvPort,
    run: &EpicRun,
    id: &str,
    info: Option<&ct_hub_store::EpicSessionInfo>,
    now: i64,
    out: &mut TickResult,
) -> Result<(), String> {
    // Interrompida (ambiente reiniciado): retoma a mesma conversa, sem
    // contar tentativa, até o limite da hora (#341). Fora do ar, espera.
    if info
        .as_ref()
        .is_some_and(|i| i.state == ct_core::SessionState::Interrupted)
    {
        if !port.online(&run.env_id) {
            return Ok(());
        }
        let revived = hub
            .lock()
            .epic_run_events_tail(run.id, 200)
            .map_err(ledger_err)?
            .iter()
            .filter(|e| e.kind == "plan_revived" && now - e.at < 3_600_000)
            .count();
        if revived < super::plan::REVIVE_MAX_PER_HOUR {
            let params = json!({ "session_id": id, "prompt": PLAN_RESUME_PROMPT });
            match port
                .call(run.env_id.clone(), "session.resume", params)
                .await
            {
                Err((c, _)) if transient(c) => return Ok(()),
                Ok(v) => {
                    if let Some(new) = v.get("id").and_then(Value::as_str) {
                        let h = hub.lock();
                        h.set_epic_run_plan_session(run.id, Some(new), now)
                            .map_err(ledger_err)?;
                        if record(
                            &h,
                            ev(
                                run,
                                now,
                                "plan_revived",
                                None,
                                format!(
                                    "a sessão de plano foi interrompida (ambiente \
                                     reiniciado); retomada {} de {}",
                                    revived + 1,
                                    super::plan::REVIVE_MAX_PER_HOUR
                                ),
                            ),
                        )
                        .map_err(ledger_err)?
                        {
                            out.changed += 1;
                        }
                        return Ok(());
                    }
                }
                // Sem como retomar: segue como sessão encerrada.
                Err(_) => {}
            }
        }
    }
    let h = hub.lock();
    h.set_epic_run_plan_session(run.id, None, now)
        .map_err(ledger_err)?;
    let attempts = plan_attempts(&h, run.id).map_err(ledger_err)?;
    if attempts >= PLAN_MAX_ATTEMPTS {
        ask_plan_decision(
            &h,
            run,
            now,
            format!(
                "A sessão de plano terminou {attempts} vez(es) seguidas sem gravar o plano. \
                 Veja a última sessão de plano para saber o motivo e corrija-o antes de \
                 tentar de novo; para desistir, cancele a execução."
            ),
            out,
        )
        .map_err(ledger_err)?;
        return Ok(());
    }
    if record(
        &h,
        ev(
            run,
            now,
            "plan_failed",
            None,
            format!(
                "a sessão de plano terminou sem gravar o plano (tentativa {attempts} de \
                 {PLAN_MAX_ATTEMPTS}): o hub inicia outra"
            ),
        ),
    )
    .map_err(ledger_err)?
    {
        out.changed += 1;
    }
    Ok(())
}

/// Inicia (ou reinicia) a sessão de plano da execução em `planejando` ou
/// `replanejando`. Com o pedido de outro plano pendente e a sessão anterior
/// viva, manda o pedido a ela em vez de abrir outra (#442).
async fn plan_session(
    hub: &SharedHub,
    port: &dyn EnvPort,
    ctx: &RunCtx,
    wip: &str,
    protocol: Option<(u32, u32)>,
    now: i64,
    out: &mut TickResult,
) -> Result<(), String> {
    let run = &ctx.run;
    // Pedido `plano_falhou` pendente (#341): nenhuma sessão nova até a
    // resposta.
    if hub
        .lock()
        .epic_decisions(run.id, true)
        .map_err(ledger_err)?
        .iter()
        .any(|d| d.origin == EpicDecisionOrigin::PlanoFalhou)
    {
        return Ok(());
    }
    if let Some(id) = &run.plan_session {
        let (info, pending) = {
            let h = hub.lock();
            (
                h.epic_session_info(id).map_err(ledger_err)?,
                replan_pending(&h, run.id).map_err(ledger_err)?,
            )
        };
        let alive = match &info {
            Some(i) => i.state.is_live(),
            None => now - run.updated_at < PLAN_START_GRACE_MS,
        };
        let interrupted = info
            .as_ref()
            .is_some_and(|i| i.state == ct_core::SessionState::Interrupted);
        match (alive, pending) {
            (true, None) => {
                stalled_plan_session(hub, run, id, info.as_ref(), now, out)?;
                return Ok(());
            }
            (true, Some(reason)) => {
                if send_replan(hub, port, ctx, &reason, protocol, now, out).await? {
                    return Ok(());
                }
            }
            // A sessão terminou enquanto o plano esperava aprovação: o
            // pedido de outro plano vai a uma sessão nova, sem contar como
            // tentativa falha.
            (false, Some(_)) if !interrupted => {
                swap_plan_session(
                    hub,
                    port,
                    run,
                    id,
                    "outro plano pedido: a sessão de plano já tinha terminado; o hub inicia \
                     outra"
                        .into(),
                    now,
                    out,
                )
                .await?;
            }
            (false, _) => {
                return dead_plan_session(hub, port, run, id, info.as_ref(), now, out).await;
            }
        }
    }
    if !port.online(&run.env_id) {
        return Ok(());
    }
    if !protocol.is_some_and(|p| p >= PLAN_PROTOCOL) {
        if record(
            &hub.lock(),
            EpicRunEvent {
                reason: Some("env_outdated".into()),
                ..ev(
                    run,
                    now,
                    "refused",
                    None,
                    format!(
                        "o ambiente da execução é anterior ao protocolo {}.{}: atualize-o para \
                         a sessão de plano",
                        PLAN_PROTOCOL.0, PLAN_PROTOCOL.1
                    ),
                )
            },
        )
        .map_err(ledger_err)?
        {
            out.changed += 1;
        }
        return Ok(());
    }
    let vars = {
        let h = hub.lock();
        let subs = h
            .epic_sub_issues(ctx.project.id, run.epic)
            .map_err(ledger_err)?;
        let issues = h
            .list_issues(ctx.project.id)
            .map_err(ledger_err)?
            .into_iter()
            .filter(|i| subs.contains(&i.gh_number))
            .map(|i| PlanIssue {
                number: i.gh_number,
                title: i.title,
                state: i.state,
            })
            .collect();
        let manual = h
            .autopilot_dependencies(ctx.project.id)
            .map_err(ledger_err)?
            .into_iter()
            .filter(|d| d.source == ct_hub_store::DEP_SOURCE_MANUAL && subs.contains(&d.number))
            .map(|d| (d.number, d.blocker, d.removed))
            .collect();
        // Replanejamento (#300): o plano em vigor, os nós e o motivo.
        let replan = match run.plan_version {
            Some(v) if run.status == EpicRunStatus::Replanejando => {
                let models: BTreeMap<i64, Option<String>> = h
                    .epic_plan(run.id, v)
                    .map_err(ledger_err)?
                    .map(|p| p.nodes.into_iter().map(|n| (n.number, n.model)).collect())
                    .unwrap_or_default();
                let nodes = h
                    .epic_nodes(run.id)
                    .map_err(ledger_err)?
                    .into_iter()
                    .map(|n| {
                        (
                            n.number,
                            n.state.as_str().to_string(),
                            models.get(&n.number).cloned().flatten(),
                        )
                    })
                    .collect();
                let reason = h
                    .epic_run_events_tail(run.id, 200)
                    .map_err(ledger_err)?
                    .into_iter()
                    .rev()
                    .find(|e| {
                        e.kind == "replan_requested"
                            || (e.kind == "decided"
                                && (e.message.contains("replanejar")
                                    || e.message.contains("respondido: incluir")))
                    })
                    .map(|e| e.message)
                    .unwrap_or_default();
                Some(prompt::ReplanVars {
                    version: v,
                    nodes,
                    reason,
                })
            }
            _ => None,
        };
        PlanVars {
            replan,
            owner: run.owner.clone(),
            repo: run.repo.clone(),
            epic_ref: ctx.project.item_ref(run.epic),
            epic_title: ctx.epic_title.clone(),
            wip: wip.to_string(),
            issues,
            manual,
        }
    };
    let params = json!({
        "owner": run.owner,
        "repo": run.repo,
        "prompt": prompt::plan_prompt(&vars),
        "epic_plan": run.epic,
        "model": run.plan_model.as_deref().unwrap_or(prompt::PLAN_MODEL_DEFAULT),
        "effort": run.plan_effort.as_deref().unwrap_or(prompt::PLAN_EFFORT_DEFAULT),
    });
    match port
        .call(run.env_id.clone(), "session.start_project", params)
        .await
    {
        Ok(v) => {
            let id = v.get("id").and_then(Value::as_str).map(String::from);
            let h = hub.lock();
            h.set_epic_run_plan_session(run.id, id.as_deref(), now)
                .map_err(ledger_err)?;
            if record(
                &h,
                ev(
                    run,
                    now,
                    "plan_started",
                    None,
                    "sessão de plano iniciada".into(),
                ),
            )
            .map_err(ledger_err)?
            {
                out.changed += 1;
            }
        }
        Err((c, _)) if transient(c) => {}
        // Sem token de agente, a sessão não teria como gravar o plano: o
        // desenvolvedor decide, em vez de o hub tentar a cada ciclo (#341).
        Err((c, m)) if c == ct_http::sync::AGENT_TOKEN_MISSING => {
            ask_plan_decision(
                &hub.lock(),
                run,
                now,
                format!("A sessão de plano não começou: {m}"),
                out,
            )
            .map_err(ledger_err)?;
        }
        Err((_, m)) => {
            if record(
                &hub.lock(),
                ev(
                    run,
                    now,
                    "plan_failed",
                    None,
                    format!("o início da sessão de plano falhou: {m}"),
                ),
            )
            .map_err(ledger_err)?
            {
                out.changed += 1;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_http::rpc::RpcResult;
    use ct_hub_store::{EpicApproval, EpicPlanDraft, EpicPlanNodeInput, NewEpicRun, NewHubProject};
    use ct_ledger::{GithubSnapshot, IssueRow};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;

    const T: i64 = 1_800_000_000_000;

    #[derive(Default)]
    struct FakePort {
        calls: Mutex<Vec<(String, Value)>>,
        /// Resposta do `worktree.remove`.
        removal: Option<Value>,
        /// Protocolo do `env.info` (padrão: o atual).
        protocol: Option<&'static str>,
        /// Erro do `session.start_project`.
        plan_error: Option<(i64, String)>,
        /// Ambiente fora do ar (sem canal).
        offline: std::sync::atomic::AtomicBool,
        /// Erro do `session.resume`.
        resume_error: Mutex<Option<(i64, String)>>,
        /// Resposta do `epic_run.prepare` (padrão: criada da base).
        prepare: Mutex<Option<Value>>,
        /// Erro do `session.continue`.
        continue_error: Option<(i64, String)>,
    }

    impl FakePort {
        fn methods(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(m, _)| m.clone())
                .collect()
        }
        fn call_of(&self, method: &str) -> Option<Value> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .find(|(m, _)| m == method)
                .map(|(_, p)| p.clone())
        }
    }

    impl EnvPort for FakePort {
        fn online(&self, _: &str) -> bool {
            !self.offline.load(Ordering::Relaxed)
        }
        fn call(
            &self,
            _env: String,
            method: &'static str,
            params: Value,
        ) -> Pin<Box<dyn Future<Output = RpcResult> + Send + '_>> {
            let n = params.get("gh_number").and_then(Value::as_i64).unwrap_or(0);
            if method != "env.info" {
                self.calls
                    .lock()
                    .unwrap()
                    .push((method.to_string(), params.clone()));
            }
            if method == "session.start_project" {
                if let Some(e) = self.plan_error.clone() {
                    return Box::pin(async move { Err(e) });
                }
            }
            if method == "session.continue" {
                if let Some(e) = self.continue_error.clone() {
                    return Box::pin(async move { Err(e) });
                }
            }
            if method == "session.resume" {
                if let Some(e) = self.resume_error.lock().unwrap().clone() {
                    return Box::pin(async move { Err(e) });
                }
            }
            let plans = self
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(m, _)| m == "session.start_project")
                .count();
            let r =
                match method {
                    "env.info" => json!({ "protocol": self.protocol.unwrap_or("2.29") }),
                    "session.start" => json!({ "id": format!("s-{n}"), "cwd": format!("/wt/{n}") }),
                    "session.start_project" => json!({ "id": format!("s-plano-{plans}") }),
                    "session.resume" => {
                        let old = params["session_id"].as_str().unwrap_or_default();
                        json!({ "id": format!("{old}-r") })
                    }
                    "epic_run.prepare" => self.prepare.lock().unwrap().clone().unwrap_or_else(
                        || json!({ "branch": "wip/10-acme-10", "published": "base" }),
                    ),
                    "worktree.remove" => self.removal.clone().unwrap_or(json!({ "removed": true })),
                    _ => json!({}),
                };
            Box::pin(async move { Ok(r) })
        }
    }

    fn issue(n: i64, parent: Option<i64>) -> IssueRow {
        IssueRow {
            gh_number: n,
            title: format!("ACME-{n}"),
            state: "open".into(),
            url: String::new(),
            updated_at: 1,
            parent_number: parent,
            ..Default::default()
        }
    }

    /// Hub com o épico 10 (branch `wip/10-x`), as sub-issues 11 e 12 e o
    /// ambiente `env-a`.
    fn setup(hub: &Hub) -> i64 {
        let pid = hub
            .add_project(&NewHubProject {
                owner: "acme".into(),
                repo: "acme-web".into(),
                name: "acme-web".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap()
            .project
            .id;
        hub.apply_github(
            &GithubSnapshot {
                project_id: pid,
                issues: vec![issue(10, None), issue(11, Some(10)), issue(12, Some(10))],
                ..Default::default()
            },
            "env-a",
        )
        .unwrap();
        hub.conn()
            .execute_batch(&format!(
                "INSERT INTO env (env_id, name, created_at, last_seen_at) VALUES ('env-a', 'a', 1, 1);
                 INSERT INTO work_item (project_id, gh_number, kind, status, branch, created_at)
                   VALUES ({pid}, 10, 'epic', 'em_execucao', 'wip/10-x', 1);"
            ))
            .unwrap();
        pid
    }

    fn new_run(pid: i64) -> NewEpicRun {
        NewEpicRun {
            project_id: pid,
            epic: 10,
            env_id: "env-a".into(),
            started_by: "fulano".into(),
            max_parallel: None,
            plan_model: None,
            plan_effort: None,
        }
    }

    /// Execução aprovada com 11 e 12 (12 bloqueada pela 11).
    fn approved(hub: &Hub, pid: i64) -> EpicRun {
        let run = hub.create_epic_run(&new_run(pid), T).unwrap();
        hub.set_dependency_manual(pid, 12, 11, ct_hub_store::ManualEdit::Add, "", T)
            .unwrap();
        let node = |n: i64| EpicPlanNodeInput {
            number: n,
            model: Some("sonnet".into()),
            effort: Some("low".into()),
            areas: vec![],
            reason: String::new(),
        };
        hub.save_epic_plan_draft(
            run.id,
            &EpicPlanDraft {
                nodes: vec![node(11), node(12)],
                ..Default::default()
            },
            T,
        )
        .unwrap();
        hub.approve_epic_plan(
            run.id,
            &EpicApproval {
                version: 1,
                approved_by: "fulano".into(),
                max_parallel: 2,
                code_review: false,
                fingerprints: Default::default(),
            },
            T,
        )
        .unwrap()
    }

    fn kinds(hub: &Hub, run: i64) -> Vec<String> {
        hub.epic_run_events(run, 0, 100)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect()
    }

    /// Rascunho de uma sub-issue gravado pela sessão de plano.
    fn save_plan(hub: &SharedHub, run: i64, at: i64) -> i64 {
        hub.lock()
            .save_epic_plan_draft(
                run,
                &EpicPlanDraft {
                    nodes: vec![EpicPlanNodeInput {
                        number: 11,
                        model: Some("haiku".into()),
                        ..Default::default()
                    }],
                    session_id: Some("s-plano-1".into()),
                    ..Default::default()
                },
                at,
            )
            .unwrap()
            .version
    }

    fn approve(hub: &SharedHub, run: i64, version: i64, at: i64) {
        hub.lock()
            .approve_epic_plan(
                run,
                &EpicApproval {
                    version,
                    approved_by: "fulano".into(),
                    max_parallel: 2,
                    code_review: false,
                    fingerprints: Default::default(),
                },
                at,
            )
            .unwrap();
    }

    fn kills(port: &FakePort) -> usize {
        port.methods()
            .iter()
            .filter(|m| *m == "session.kill")
            .count()
    }

    /// #442: o plano gravado espera aprovação com a sessão de plano viva, sem
    /// aviso de parada; a aprovação a encerra.
    #[tokio::test]
    async fn sessao_de_plano_fica_viva_ate_a_aprovacao() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        let port = FakePort::default();
        tick(&hub, &port, T).await.unwrap();
        let p = port.call_of("session.start_project").unwrap();
        assert_eq!(p["epic_plan"], 10);
        assert_eq!(p["model"], "opus");
        assert!(
            p["prompt"].as_str().unwrap().contains("- #11 ACME-11"),
            "{p}"
        );
        let r = hub.lock().epic_run(run.id).unwrap().unwrap();
        assert_eq!(r.plan_session.as_deref(), Some("s-plano-1"));
        // Viva (ainda desconhecida, na folga): não inicia outra.
        tick(&hub, &port, T + 60_000).await.unwrap();
        assert_eq!(starts(&port), 1);
        // O plano chegou: a sessão segue viva, ociosa, sem pedido de parada
        // nem com o teto de duração estourado.
        mirror_session(&hub.lock(), "s-plano-1", "idle");
        assert_eq!(save_plan(&hub, run.id, T + 1), 1);
        for at in [
            T + 120_000,
            T + 4 * super::plan::IDLE_NO_SAVE_MS,
            T + 2 * super::plan::PLAN_SESSION_MAX_MS,
        ] {
            let r = tick(&hub, &port, at).await.unwrap();
            assert_eq!(r.decisions, 0);
        }
        assert_eq!(kills(&port), 0);
        assert_eq!(starts(&port), 1);
        assert!(pending_stalls(&hub, run.id).is_empty());
        let r = hub.lock().epic_run(run.id).unwrap().unwrap();
        assert_eq!(r.status, EpicRunStatus::AguardandoAprovacao);
        assert_eq!(r.plan_session.as_deref(), Some("s-plano-1"));
        assert_eq!(kinds(&hub.lock(), run.id), vec!["plan_started"]);
        // A mesma sessão regrava: versão nova para aprovar, sessão viva.
        assert_eq!(save_plan(&hub, run.id, T + 3 * 60_000), 2);
        tick(&hub, &port, T + 4 * 60_000).await.unwrap();
        assert_eq!(kills(&port), 0);
        // Aprovada: a sessão de plano é encerrada.
        approve(&hub, run.id, 2, T + 5 * 60_000);
        tick(&hub, &port, T + 6 * 60_000).await.unwrap();
        assert_eq!(
            port.call_of("session.kill").unwrap()["session_id"],
            "s-plano-1"
        );
        let r = hub.lock().epic_run(run.id).unwrap().unwrap();
        assert_eq!(r.plan_session, None);
        let events = hub.lock().epic_run_events(run.id, 0, 100).unwrap();
        let ended: Vec<_> = events
            .iter()
            .filter(|e| e.kind == "plan_session_ended")
            .collect();
        assert_eq!(ended.len(), 1, "{events:?}");
        assert!(ended[0].message.contains("plano aprovado"), "{events:?}");
    }

    /// Pede outro plano como o `hub.epic_run.replan` faz.
    fn request_replan(hub: &SharedHub, run: i64, reason: &str, at: i64) {
        let h = hub.lock();
        h.set_epic_run_status(run, EpicRunStatus::Planejando, None, None, at)
            .unwrap();
        h.add_epic_run_event(&EpicRunEvent {
            run_id: run,
            at,
            kind: "replan_requested".into(),
            message: format!("outro plano pedido: {reason}"),
            ..Default::default()
        })
        .unwrap();
    }

    /// #442: "pedir outro plano" manda o pedido à sessão de plano viva, uma
    /// vez, sem abrir outra; o prazo de parada conta do envio, e a versão
    /// regravada é nova.
    #[tokio::test]
    async fn outro_plano_vai_para_a_mesma_sessao() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        let port = FakePort {
            protocol: Some("2.36"),
            ..Default::default()
        };
        tick(&hub, &port, T).await.unwrap();
        mirror_session(&hub.lock(), "s-plano-1", "idle");
        save_plan(&hub, run.id, T + 1);
        let t1 = T + 30 * 60_000;
        request_replan(&hub, run.id, "junte a 11 e a 12", t1);
        tick(&hub, &port, t1 + 1).await.unwrap();
        let c = port.call_of("session.continue").unwrap();
        assert_eq!(c["session_id"], "s-plano-1");
        let text = c["text"].as_str().unwrap();
        assert!(text.contains("Motivo: junte a 11 e a 12"), "{text}");
        assert!(text.contains("epic_set_plan"), "{text}");
        assert_eq!(starts(&port), 1, "não abriu outra sessão");
        assert_eq!(kills(&port), 0);
        // Ociosa há mais de 15 min desde o início, mas o prazo conta do
        // envio: nada de pedido de parada, nem de envio repetido.
        let r = tick(&hub, &port, t1 + 2 * 60_000).await.unwrap();
        assert_eq!(r.decisions, 0);
        assert_eq!(
            port.methods()
                .iter()
                .filter(|m| *m == "session.continue")
                .count(),
            1
        );
        let r = tick(&hub, &port, t1 + 1 + super::plan::IDLE_NO_SAVE_MS)
            .await
            .unwrap();
        assert_eq!(r.decisions, 1, "ociosa 15 min depois do pedido");
        {
            let h = hub.lock();
            for d in h.epic_decisions(run.id, true).unwrap() {
                h.answer_epic_decision(d.id, "assumir", "fulano", t1 + 2)
                    .unwrap();
            }
        }
        // A sessão regrava: versão nova, e a sessão segue viva.
        assert_eq!(save_plan(&hub, run.id, t1 + 20 * 60_000), 2);
        let r = hub.lock().epic_run(run.id).unwrap().unwrap();
        assert_eq!(r.status, EpicRunStatus::AguardandoAprovacao);
        assert_eq!(r.plan_session.as_deref(), Some("s-plano-1"));
        let k = kinds(&hub.lock(), run.id);
        assert!(k.contains(&"plan_replan_sent".to_string()), "{k:?}");
        assert!(!k.contains(&"plan_session_ended".to_string()), "{k:?}");
        assert!(!k.contains(&"plan_failed".to_string()), "{k:?}");
    }

    /// #442: sem como mandar o pedido à sessão viva (ambiente antigo ou
    /// envio recusado), ou com a sessão já encerrada, a sessão é trocada por
    /// uma nova, sem contar tentativa falha.
    #[tokio::test]
    async fn outro_plano_troca_a_sessao_quando_nao_da_para_reaproveitar() {
        for case in ["antigo", "recusado", "encerrada"] {
            let hub = SharedHub::new(Hub::open_in_memory().unwrap());
            let pid = setup(&hub.lock());
            let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
            let port = FakePort {
                protocol: Some(if case == "antigo" { "2.35" } else { "2.36" }),
                continue_error: (case == "recusado")
                    .then(|| (-32602, "sessão s-plano-1 não está rodando".to_string())),
                ..Default::default()
            };
            tick(&hub, &port, T).await.unwrap();
            mirror_session(
                &hub.lock(),
                "s-plano-1",
                if case == "encerrada" {
                    "exited"
                } else {
                    "idle"
                },
            );
            save_plan(&hub, run.id, T + 1);
            request_replan(&hub, run.id, "outra ordem", T + 60_000);
            tick(&hub, &port, T + 120_000).await.unwrap();
            assert_eq!(starts(&port), 2, "{case}");
            let r = hub.lock().epic_run(run.id).unwrap().unwrap();
            assert_eq!(r.plan_session.as_deref(), Some("s-plano-2"), "{case}");
            let k: Vec<String> = kinds(&hub.lock(), run.id)
                .into_iter()
                .filter(|k| k.starts_with("plan_"))
                .collect();
            assert_eq!(
                k,
                vec!["plan_started", "plan_session_ended", "plan_started"],
                "{case}"
            );
            assert_eq!(kills(&port), 1, "{case}");
            // A sessão nova recebe o prompt inteiro: nada de pedido repetido.
            tick(&hub, &port, T + 180_000).await.unwrap();
            assert_eq!(starts(&port), 2, "{case}");
        }
    }

    fn starts(port: &FakePort) -> usize {
        port.methods()
            .iter()
            .filter(|m| *m == "session.start_project")
            .count()
    }

    /// #341: sem a `wip` no hub, o ambiente a prepara e o plano começa no
    /// mesmo ciclo, com ela no prompt.
    #[tokio::test]
    async fn sem_wip_o_ambiente_prepara_e_o_plano_comeca() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        hub.lock()
            .conn()
            .execute(
                "UPDATE work_item SET branch = NULL WHERE gh_number = 10",
                [],
            )
            .unwrap();
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        let port = FakePort::default();
        tick(&hub, &port, T).await.unwrap();
        let p = port.call_of("epic_run.prepare").unwrap();
        assert_eq!(
            (p["epic"].as_i64(), p["title"].as_str()),
            (Some(10), Some("ACME-10"))
        );
        assert_eq!(
            hub.lock()
                .find_work_item("acme", "acme-web", 10)
                .unwrap()
                .unwrap()
                .branch
                .as_deref(),
            Some("wip/10-acme-10")
        );
        let p = port.call_of("session.start_project").unwrap();
        assert!(
            p["prompt"].as_str().unwrap().contains("wip/10-acme-10"),
            "{p}"
        );
        assert_eq!(
            kinds(&hub.lock(), run.id),
            vec!["wip_ready", "plan_started"]
        );
        // Com a `wip` no espelho, não pede de novo.
        tick(&hub, &port, T + 60_000).await.unwrap();
        assert_eq!(
            port.methods()
                .iter()
                .filter(|m| *m == "epic_run.prepare")
                .count(),
            1
        );
    }

    /// #341: ambiente anterior ao `epic_run.prepare` = recusa com o motivo,
    /// sem sessão.
    #[tokio::test]
    async fn sem_wip_e_ambiente_antigo_recusa() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        hub.lock()
            .conn()
            .execute(
                "UPDATE work_item SET branch = NULL WHERE gh_number = 10",
                [],
            )
            .unwrap();
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        let port = FakePort {
            protocol: Some("2.28"),
            ..Default::default()
        };
        tick(&hub, &port, T).await.unwrap();
        tick(&hub, &port, T + 60_000).await.unwrap();
        assert!(port.methods().is_empty(), "{:?}", port.methods());
        let ev = hub.lock().epic_run_events(run.id, 0, 10).unwrap();
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].reason.as_deref(), Some("sem_wip"));
        assert!(ev[0].message.contains("2.29"), "{ev:?}");
    }

    /// #341: a sessão de plano que termina sem plano é reaberta até
    /// `PLAN_MAX_ATTEMPTS`; depois, o pedido `plano_falhou` segura o motor
    /// até a resposta.
    #[tokio::test]
    async fn plano_nao_gravado_para_no_limite_e_pede_decisao() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        let port = FakePort::default();
        // A sessão some sem plano: passada a folga, conta como encerrada.
        let clock = std::cell::Cell::new(T);
        let next = || {
            clock.set(clock.get() + PLAN_START_GRACE_MS + 1);
            clock.get()
        };
        tick(&hub, &port, next()).await.unwrap(); // 1ª sessão
        tick(&hub, &port, next()).await.unwrap(); // encerrada: tentativa 1
        tick(&hub, &port, next()).await.unwrap(); // 2ª sessão
        assert_eq!(starts(&port), 2);
        let r = tick(&hub, &port, next()).await.unwrap(); // encerrada: pedido
        assert_eq!(r.decisions, 1);
        let d = hub.lock().epic_decisions(run.id, true).unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].origin, EpicDecisionOrigin::PlanoFalhou);
        assert_eq!(d[0].number, None);
        assert_eq!(d[0].options, vec!["tentar_de_novo"]);
        // Pendente: nenhuma sessão nova, nem pedido repetido.
        for _ in 0..3 {
            let r = tick(&hub, &port, next()).await.unwrap();
            assert_eq!(r.decisions, 0);
        }
        assert_eq!(starts(&port), 2);
        // Tentar de novo: zera a contagem e abre outra sessão.
        let now = clock.get();
        {
            let h = hub.lock();
            let d = h
                .answer_epic_decision(d[0].id, "tentar_de_novo", "fulano", now)
                .unwrap();
            crate::epic_run::rpc::apply_answer(&h, &run, &d, None, now).unwrap();
            h.add_epic_run_event(&ev(&run, now, "decided", None, "respondido".into()))
                .unwrap();
        }
        tick(&hub, &port, next()).await.unwrap();
        assert_eq!(starts(&port), 3);
        tick(&hub, &port, next()).await.unwrap(); // encerrada: tentativa 1 de novo
        assert!(hub.lock().epic_decisions(run.id, true).unwrap().is_empty());
        tick(&hub, &port, next()).await.unwrap();
        assert_eq!(starts(&port), 4);
    }

    /// #341: o ambiente recusa a sessão de plano por falta de token de
    /// agente = pedido na hora, sem tentar a cada ciclo.
    #[tokio::test]
    async fn sem_token_de_agente_pede_decisao_na_hora() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        let port = FakePort {
            plan_error: Some((
                ct_http::sync::AGENT_TOKEN_MISSING,
                "ambiente sem token de agente do hub".into(),
            )),
            ..Default::default()
        };
        let r = tick(&hub, &port, T).await.unwrap();
        assert_eq!(r.decisions, 1);
        let d = hub.lock().epic_decisions(run.id, true).unwrap();
        assert_eq!(d[0].origin, EpicDecisionOrigin::PlanoFalhou);
        assert!(d[0].text.contains("sem token de agente"), "{d:?}");
        tick(&hub, &port, T + 60_000).await.unwrap();
        tick(&hub, &port, T + 120_000).await.unwrap();
        assert_eq!(starts(&port), 1, "{:?}", port.methods());
    }

    #[tokio::test]
    async fn inicia_da_wip_com_o_modelo_e_continua_depois_de_reabrir_o_hub() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("hub.db");
        let (pid, run) = {
            let hub = Hub::open(&db).unwrap();
            let pid = setup(&hub);
            let run = approved(&hub, pid);
            (pid, run)
        };
        let _ = pid;
        let hub = SharedHub::new(Hub::open(&db).unwrap());
        let port = FakePort::default();
        // Ciclo 1: a 11 fica pronta (a 12 espera a 11).
        tick(&hub, &port, T + 1).await.unwrap();
        // Ciclo 2: inicia a 11.
        tick(&hub, &port, T + 2).await.unwrap();
        let p = port.call_of("session.start").unwrap();
        assert_eq!(p["gh_number"], 11);
        assert_eq!(p["epic_run"]["base"], "wip/10-x");
        assert_eq!(
            (p["model"].as_str(), p["effort"].as_str()),
            (Some("sonnet"), Some("low"))
        );
        assert!(p["prompt"].as_str().unwrap().contains("Closes #11"), "{p}");
        let n = hub.lock().epic_node(run.id, 11).unwrap().unwrap();
        assert_eq!(n.state, EpicNodeState::EmExecucao);
        assert_eq!(n.session_id.as_deref(), Some("s-11"));
        assert_eq!(n.worktree.as_deref(), Some("/wt/11"));
        // "Reinício" do hub: reabre o banco e segue do estado gravado, sem
        // iniciar a 11 de novo nem a 12 (bloqueada).
        drop(hub);
        let hub = SharedHub::new(Hub::open(&db).unwrap());
        let port = FakePort::default();
        tick(&hub, &port, T + 3).await.unwrap();
        assert!(
            port.call_of("session.start").is_none(),
            "{:?}",
            port.methods()
        );
        assert_eq!(
            hub.lock().epic_node(run.id, 12).unwrap().unwrap().state,
            EpicNodeState::Pendente
        );
    }

    #[tokio::test]
    async fn worktree_mesclado_sai_uma_vez_e_o_bloqueio_fica_no_no() {
        for (removal, reason) in [
            (json!({ "removed": true }), None),
            (
                json!({ "removed": false, "reason": "mudança não commitada: x.txt" }),
                Some("worktree mantido: mudança não commitada: x.txt"),
            ),
        ] {
            let hub = SharedHub::new(Hub::open_in_memory().unwrap());
            let pid = setup(&hub.lock());
            let run = approved(&hub.lock(), pid);
            {
                let h = hub.lock();
                for to in [
                    EpicNodeState::Pronta,
                    EpicNodeState::EmExecucao,
                    EpicNodeState::EmPr,
                    EpicNodeState::Mesclada,
                ] {
                    h.set_epic_node_state(run.id, 11, to, None, T).unwrap();
                }
                h.update_epic_node(
                    run.id,
                    11,
                    &EpicNodePatch {
                        worktree: Some(Some("/wt/11".into())),
                        ..Default::default()
                    },
                    T,
                )
                .unwrap();
            }
            let port = FakePort {
                removal: Some(removal),
                ..Default::default()
            };
            tick(&hub, &port, T + 1).await.unwrap();
            let p = port.call_of("worktree.remove").unwrap();
            assert_eq!(
                (p["gh_number"].as_i64(), p["repo"].as_str()),
                (Some(11), Some("acme-web"))
            );
            let n = hub.lock().epic_node(run.id, 11).unwrap().unwrap();
            assert_eq!((n.worktree, n.reason.as_deref()), (None, reason));
            // A execução segue: a 12 ficou pronta e inicia no ciclo seguinte.
            tick(&hub, &port, T + 2).await.unwrap();
            assert_eq!(
                port.methods()
                    .iter()
                    .filter(|m| *m == "worktree.remove")
                    .count(),
                1
            );
            assert_eq!(port.call_of("session.start").unwrap()["gh_number"], 12);
            let k = kinds(&hub.lock(), run.id);
            assert!(
                k.contains(&if reason.is_none() {
                    "worktree_removed".to_string()
                } else {
                    "worktree_kept".to_string()
                }),
                "{k:?}"
            );
        }
    }

    #[tokio::test]
    async fn entrada_humana_no_hub_assume_o_no() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = approved(&hub.lock(), pid);
        {
            let h = hub.lock();
            for to in [EpicNodeState::Pronta, EpicNodeState::EmExecucao] {
                h.set_epic_node_state(run.id, 11, to, None, T).unwrap();
            }
            h.update_epic_node(
                run.id,
                11,
                &EpicNodePatch {
                    session_id: Some(Some("s-11".into())),
                    ..Default::default()
                },
                T,
            )
            .unwrap();
            let wi = h
                .find_work_item("acme", "acme-web", 10)
                .unwrap()
                .unwrap()
                .id;
            h.conn()
                .execute_batch(&format!(
                    "INSERT INTO session (id, env_id, work_item_id, tool, cwd, state, started_at,
                                          last_event_at)
                       VALUES ('s-11', 'env-a', {wi}, 'claude', '/wt/11', 'running', {T}, {T});
                     INSERT INTO event (uid, env_id, hlc, ts, project_id, work_item_id,
                                        session_id, type, payload)
                       VALUES ('u-1', 'env-a', 1, {t}, {pid}, {wi}, 's-11', 'human_input', '{{}}');",
                    t = T + 5
                ))
                .unwrap();
            assert_eq!(h.last_human_input("s-11").unwrap(), Some(T + 5));
        }
        let port = FakePort::default();
        tick(&hub, &port, T + 10).await.unwrap();
        let n = hub.lock().epic_node(run.id, 11).unwrap().unwrap();
        assert_eq!(
            (n.state, n.assumed_since),
            (EpicNodeState::Assumida, Some(T + 10))
        );
        assert!(kinds(&hub.lock(), run.id).contains(&"assumed".to_string()));
    }

    /// Sessão do espelho do hub para o nó, no estado dado.
    fn mirror_session(h: &Hub, id: &str, state: &str) {
        let wi = h
            .find_work_item("acme", "acme-web", 11)
            .unwrap()
            .map(|w| w.id)
            .unwrap_or_else(|| {
                h.find_work_item("acme", "acme-web", 10)
                    .unwrap()
                    .unwrap()
                    .id
            });
        h.conn()
            .execute(
                "INSERT INTO session (id, env_id, work_item_id, tool, cwd, state, started_at,
                                      last_event_at)
                   VALUES (?1, 'env-a', ?2, 'claude', '/wt/11', ?3, ?4, ?4)
                 ON CONFLICT (id) DO UPDATE SET state = excluded.state",
                rusqlite::params![id, wi, state, T],
            )
            .unwrap();
    }

    /// #341: o ambiente sai do ar no meio da execução e volta reiniciado (a
    /// sessão da sub-issue `interrupted`): o motor espera sem pedir decisão,
    /// retoma a conversa com `session.resume`, segue na sessão nova e, se a
    /// retomada for recusada, aí pede decisão.
    #[tokio::test]
    async fn ambiente_fora_do_ar_e_reiniciado_retoma_a_sub_issue() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = approved(&hub.lock(), pid);
        {
            let h = hub.lock();
            for to in [EpicNodeState::Pronta, EpicNodeState::EmExecucao] {
                h.set_epic_node_state(run.id, 11, to, None, T).unwrap();
            }
            h.update_epic_node(
                run.id,
                11,
                &EpicNodePatch {
                    session_id: Some(Some("s-11".into())),
                    ..Default::default()
                },
                T,
            )
            .unwrap();
            mirror_session(&h, "s-11", "running");
        }
        let port = FakePort::default();
        let node = |hub: &SharedHub| hub.lock().epic_node(run.id, 11).unwrap().unwrap();

        // Fora do ar: nada vai ao ambiente, nada é pedido, nada muda.
        port.offline.store(true, Ordering::Relaxed);
        for i in 1..=3 {
            let r = tick(&hub, &port, T + i * 60_000).await.unwrap();
            assert_eq!(r.decisions, 0);
        }
        // O ambiente reiniciou: a sessão aparece interrompida, ainda sem canal.
        mirror_session(&hub.lock(), "s-11", "interrupted");
        tick(&hub, &port, T + 4 * 60_000).await.unwrap();
        assert!(port.methods().is_empty(), "{:?}", port.methods());
        assert!(hub.lock().epic_decisions(run.id, true).unwrap().is_empty());
        assert_eq!(node(&hub).state, EpicNodeState::EmExecucao);

        // De volta: retoma a conversa e o nó passa à sessão nova.
        port.offline.store(false, Ordering::Relaxed);
        let r = tick(&hub, &port, T + 5 * 60_000).await.unwrap();
        assert_eq!(r.decisions, 0);
        assert_eq!(
            port.call_of("session.resume").unwrap()["session_id"],
            "s-11"
        );
        let n = node(&hub);
        assert_eq!(
            (n.state, n.session_id.as_deref()),
            (EpicNodeState::EmExecucao, Some("s-11-r"))
        );
        assert!(kinds(&hub.lock(), run.id).contains(&"revived".to_string()));
        // A sessão nova roda: nada a fazer, nenhuma retomada a mais.
        mirror_session(&hub.lock(), "s-11-r", "running");
        tick(&hub, &port, T + 6 * 60_000).await.unwrap();
        let resumes = |p: &FakePort| {
            p.methods()
                .iter()
                .filter(|m| *m == "session.resume")
                .count()
        };
        assert_eq!(resumes(&port), 1);
        assert!(hub.lock().epic_decisions(run.id, true).unwrap().is_empty());

        // Caiu de novo e a retomada é recusada: pedido sem_progresso.
        mirror_session(&hub.lock(), "s-11-r", "interrupted");
        *port.resume_error.lock().unwrap() =
            Some((-32602, "transcript da sessão foi perdido".into()));
        let r = tick(&hub, &port, T + 7 * 60_000).await.unwrap();
        assert_eq!(r.decisions, 1);
        let d = hub.lock().epic_decisions(run.id, true).unwrap();
        assert_eq!(
            (d[0].number, d[0].origin),
            (Some(11), EpicDecisionOrigin::SemProgresso)
        );
        assert!(d[0].text.contains("transcript"), "{d:?}");
        assert_eq!(node(&hub).state, EpicNodeState::Bloqueada);
    }

    /// #341: a sessão `running` cujo último evento é um `needs_human`
    /// (pedido de permissão) vira pedido de decisão depois do prazo.
    #[tokio::test]
    async fn sessao_parada_num_pedido_de_permissao_pede_decisao() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = approved(&hub.lock(), pid);
        {
            let h = hub.lock();
            for to in [EpicNodeState::Pronta, EpicNodeState::EmExecucao] {
                h.set_epic_node_state(run.id, 11, to, None, T).unwrap();
            }
            h.update_epic_node(
                run.id,
                11,
                &EpicNodePatch {
                    session_id: Some(Some("s-11".into())),
                    ..Default::default()
                },
                T,
            )
            .unwrap();
            mirror_session(&h, "s-11", "running");
            let wi = h
                .find_work_item("acme", "acme-web", 10)
                .unwrap()
                .unwrap()
                .id;
            h.conn()
                .execute_batch(&format!(
                    "UPDATE session SET last_event_at = {t} WHERE id = 's-11';
                     INSERT INTO event (uid, env_id, hlc, ts, project_id, work_item_id,
                                        session_id, type, payload)
                       VALUES ('u-nh', 'env-a', 1, {t}, {pid}, {wi}, 's-11', 'needs_human',
                               '{{\"message\":\"Claude needs your permission\"}}');",
                    t = T + 10
                ))
                .unwrap();
        }
        let port = FakePort::default();
        let r = tick(&hub, &port, T + 60_000).await.unwrap();
        assert_eq!(r.decisions, 0, "antes do prazo");
        let r = tick(&hub, &port, T + 10 + super::plan::WAITING_HUMAN_MS)
            .await
            .unwrap();
        assert_eq!(r.decisions, 1);
        let d = hub.lock().epic_decisions(run.id, true).unwrap();
        assert!(d[0].text.contains("needs your permission"), "{d:?}");
        assert_eq!(
            hub.lock().epic_node(run.id, 11).unwrap().unwrap().state,
            EpicNodeState::Bloqueada
        );
    }

    /// A sessão de plano iniciada e conhecida do hub, no estado `state`
    /// (#400).
    async fn plan_running(hub: &SharedHub, port: &FakePort, state: &str) -> EpicRun {
        let pid = setup(&hub.lock());
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        tick(hub, port, T).await.unwrap();
        mirror_session(&hub.lock(), "s-plano-1", state);
        hub.lock().epic_run(run.id).unwrap().unwrap()
    }

    fn pending_stalls(hub: &SharedHub, run: i64) -> Vec<ct_hub_store::EpicDecision> {
        hub.lock()
            .epic_decisions(run, true)
            .unwrap()
            .into_iter()
            .filter(|d| d.origin == EpicDecisionOrigin::SemProgresso)
            .collect()
    }

    /// #400: a sessão de plano parada num pedido de permissão ou pergunta
    /// vira o pedido `sem_progresso` da execução em 5 min.
    #[tokio::test]
    async fn sessao_de_plano_esperando_o_humano_pede_decisao_em_5_min() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let port = FakePort::default();
        let run = plan_running(&hub, &port, "running").await;
        {
            let h = hub.lock();
            let wi = h
                .find_work_item("acme", "acme-web", 10)
                .unwrap()
                .unwrap()
                .id;
            h.conn()
                .execute_batch(&format!(
                    "UPDATE session SET last_event_at = {t} WHERE id = 's-plano-1';
                     INSERT INTO event (uid, env_id, hlc, ts, project_id, work_item_id,
                                        session_id, type, payload)
                       VALUES ('u-nh', 'env-a', 1, {t}, {pid}, {wi}, 's-plano-1', 'needs_human',
                               '{{\"message\":\"Claude needs your permission\"}}');",
                    t = T + 10,
                    pid = run.project_id,
                ))
                .unwrap();
        }
        let r = tick(&hub, &port, T + 60_000).await.unwrap();
        assert_eq!(r.decisions, 0, "antes do prazo");
        let r = tick(&hub, &port, T + 10 + super::plan::WAITING_HUMAN_MS)
            .await
            .unwrap();
        assert_eq!(r.decisions, 1);
        let d = pending_stalls(&hub, run.id);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].number, None);
        assert_eq!(d[0].options, vec!["assumir", "reiniciar"]);
        assert!(d[0].text.contains("sessão de plano"), "{d:?}");
        assert!(d[0].text.contains("needs your permission"), "{d:?}");
        // Sem repetir enquanto o pedido está pendente; a sessão segue viva.
        let r = tick(&hub, &port, T + 20 * 60_000).await.unwrap();
        assert_eq!(r.decisions, 0);
        assert_eq!(pending_stalls(&hub, run.id).len(), 1);
        assert_eq!(starts(&port), 1);
    }

    /// #400: ociosa sem gravar o plano (15 min) e o teto de 60 min.
    #[tokio::test]
    async fn sessao_de_plano_ociosa_ou_alem_do_teto_pede_decisao() {
        // Ociosa: o último evento da sessão é a ociosidade.
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let port = FakePort::default();
        let run = plan_running(&hub, &port, "idle").await;
        let r = tick(&hub, &port, T + 14 * 60_000).await.unwrap();
        assert_eq!(r.decisions, 0);
        let r = tick(&hub, &port, T + super::plan::IDLE_NO_SAVE_MS)
            .await
            .unwrap();
        assert_eq!(r.decisions, 1);
        assert!(pending_stalls(&hub, run.id)[0].text.contains("ociosa"));
        // Rodando (parece trabalhar) além do teto.
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let port = FakePort::default();
        let run = plan_running(&hub, &port, "running").await;
        // Dentro do teto, e as mensagens do agente mantêm a sessão rodando.
        let r = tick(&hub, &port, T + super::plan::PLAN_SESSION_MAX_MS - 1)
            .await
            .unwrap();
        assert_eq!(r.decisions, 0);
        let r = tick(&hub, &port, T + super::plan::PLAN_SESSION_MAX_MS)
            .await
            .unwrap();
        assert_eq!(r.decisions, 1);
        assert!(pending_stalls(&hub, run.id)[0].text.contains("60 min"));
    }

    /// #400: "reiniciar" encerra a sessão de plano e o motor inicia outra;
    /// "assumir" deixa a sessão e dá um prazo novo, sem o pedido voltar na
    /// hora.
    #[tokio::test]
    async fn sessao_de_plano_parada_reiniciar_e_assumir() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let port = FakePort::default();
        let run = plan_running(&hub, &port, "running").await;
        let t1 = T + super::plan::PLAN_SESSION_MAX_MS;
        tick(&hub, &port, t1).await.unwrap();
        let d = pending_stalls(&hub, run.id).remove(0);
        // Assumir: a sessão fica; o prazo conta da resposta.
        {
            let h = hub.lock();
            let d = h
                .answer_epic_decision(d.id, "assumir", "fulano", t1 + 1)
                .unwrap();
            let r = h.epic_run(run.id).unwrap().unwrap();
            assert_eq!(
                super::super::rpc::apply_answer(&h, &r, &d, None, t1 + 1).unwrap(),
                None
            );
            assert_eq!(r.plan_session.as_deref(), Some("s-plano-1"));
        }
        let r = tick(&hub, &port, t1 + 2 * 60_000).await.unwrap();
        assert_eq!(r.decisions, 0);
        assert_eq!(starts(&port), 1);
        // Passado o teto outra vez, pede de novo; agora reinicia.
        let t2 = t1 + 1 + super::plan::PLAN_SESSION_MAX_MS;
        let r = tick(&hub, &port, t2).await.unwrap();
        assert_eq!(r.decisions, 1);
        let d = pending_stalls(&hub, run.id).remove(0);
        {
            let h = hub.lock();
            let d = h
                .answer_epic_decision(d.id, "reiniciar", "fulano", t2 + 1)
                .unwrap();
            let r = h.epic_run(run.id).unwrap().unwrap();
            assert_eq!(
                super::super::rpc::apply_answer(&h, &r, &d, None, t2 + 1).unwrap(),
                Some("s-plano-1".into())
            );
            assert_eq!(h.epic_run(run.id).unwrap().unwrap().plan_session, None);
        }
        tick(&hub, &port, t2 + 2).await.unwrap();
        assert_eq!(starts(&port), 2);
    }

    /// #341: a sub-issue mesclada leva junto os pedidos pendentes dela; os
    /// das outras ficam.
    #[tokio::test]
    async fn merge_encerra_os_pedidos_da_sub_issue() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = approved(&hub.lock(), pid);
        let (d11, d12) = {
            let h = hub.lock();
            for to in [
                EpicNodeState::Pronta,
                EpicNodeState::EmExecucao,
                EpicNodeState::Bloqueada,
                EpicNodeState::Mesclada,
            ] {
                h.set_epic_node_state(run.id, 11, to, None, T).unwrap();
            }
            let d11 = h
                .add_epic_decision(run.id, Some(11), EpicDecisionOrigin::CiEsgotado, "ci", T)
                .unwrap();
            let d12 = h
                .add_epic_decision(
                    run.id,
                    Some(12),
                    EpicDecisionOrigin::IssueAlterada,
                    "mudou",
                    T,
                )
                .unwrap();
            (d11.id, d12.id)
        };
        let port = FakePort::default();
        tick(&hub, &port, T + 1).await.unwrap();
        let h = hub.lock();
        let d = h.epic_decision(d11).unwrap().unwrap();
        assert_eq!(
            (d.answer.as_deref(), d.answered_by.as_deref()),
            (
                Some(ct_hub_store::DECISION_RESOLVED),
                Some(ct_hub_store::DECISION_BY_ENGINE)
            )
        );
        assert_eq!(h.epic_decision(d12).unwrap().unwrap().answer, None);
        let ev = h.epic_run_events(run.id, 0, 50).unwrap();
        assert!(ev.iter().any(|e| e.kind == "decided"
            && e.number == Some(11)
            && e.message.contains("mesclada")));
    }

    /// O espelho com o PR `pr` da sub-issue `n` mesclado na `wip/10-x`.
    fn merged_in_wip(h: &Hub, pid: i64, n: i64, pr: i64) {
        h.conn()
            .execute(
                "INSERT INTO work_item (project_id, gh_number, kind, status, created_at)
                 VALUES (?1, ?2, 'issue', 'em_execucao', 1)",
                rusqlite::params![pid, n],
            )
            .unwrap();
        let wi = h.find_work_item("acme", "acme-web", n).unwrap().unwrap().id;
        h.apply_github(
            &GithubSnapshot {
                project_id: pid,
                issues: vec![issue(10, None), issue(11, Some(10)), issue(12, Some(10))],
                prs: vec![ct_ledger::PrRow {
                    number: pr,
                    work_item_id: wi,
                    head: format!("feat/{n}"),
                    base: "wip/10-x".into(),
                    state: PrState::Merged,
                    url: String::new(),
                    updated_at: 1,
                    head_sha: None,
                }],
                ..Default::default()
            },
            "env-a",
        )
        .unwrap();
    }

    /// #395: sub-issue com o nó `pendente` e PR já mesclado na `wip` fora
    /// do motor (sessão manual): o nó vira `mesclada` e a execução segue,
    /// sem erro de ciclo.
    #[tokio::test]
    async fn sub_issue_mesclada_fora_do_motor_vira_mesclada() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = approved(&hub.lock(), pid);
        merged_in_wip(&hub.lock(), pid, 11, 13);
        let port = FakePort::default();
        tick(&hub, &port, T + 1).await.unwrap();
        let h = hub.lock();
        let n = h.epic_node(run.id, 11).unwrap().unwrap();
        assert_eq!((n.state, n.pr), (EpicNodeState::Mesclada, Some(13)));
        // A 12 (bloqueada pela 11) já começa no mesmo ciclo.
        assert_eq!(
            h.epic_node(run.id, 12).unwrap().unwrap().state,
            EpicNodeState::EmExecucao
        );
        assert!(h.epic_run_cycle_error(run.id).unwrap().is_none());
        assert!(!kinds(&h, run.id).contains(&"cycle_failed".to_string()));
    }

    /// #395: com o PR mesclado antes da aprovação, o nó já nasce `mesclada`.
    #[tokio::test]
    async fn sub_issue_mesclada_antes_da_aprovacao_nasce_mesclada() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        merged_in_wip(&hub.lock(), pid, 11, 13);
        let run = approved(&hub.lock(), pid);
        let n = hub.lock().epic_node(run.id, 11).unwrap().unwrap();
        assert_eq!((n.state, n.pr), (EpicNodeState::Mesclada, Some(13)));
        tick(&hub, &FakePort::default(), T + 1).await.unwrap();
        assert!(hub.lock().epic_run_cycle_error(run.id).unwrap().is_none());
    }

    /// #395: o ciclo que falha numa execução não para a outra; o erro vai
    /// para o log do motor com um evento só enquanto repete, e sai quando o
    /// ciclo volta a passar.
    #[tokio::test]
    async fn erro_de_uma_execucao_nao_para_as_outras() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let a = approved(&hub.lock(), pid);
        let b = {
            let h = hub.lock();
            h.conn()
                .execute(
                    "INSERT INTO work_item (project_id, gh_number, kind, status, branch, created_at)
                     VALUES (?1, 20, 'epic', 'em_execucao', 'wip/20-y', 1)",
                    rusqlite::params![pid],
                )
                .unwrap();
            h.create_epic_run(
                &NewEpicRun {
                    epic: 20,
                    ..new_run(pid)
                },
                T,
            )
            .unwrap()
        };
        assert!(a.id < b.id, "a com erro vem antes na lista");
        let set_state = |s: &str| {
            hub.lock()
                .conn()
                .execute(
                    "UPDATE epic_node SET state = ?2 WHERE run_id = ?1 AND number = 11",
                    rusqlite::params![a.id, s],
                )
                .unwrap();
        };
        set_state("quebrado");
        let port = FakePort::default();
        tick(&hub, &port, T + 1).await.unwrap();
        tick(&hub, &port, T + 60_000).await.unwrap();
        {
            let h = hub.lock();
            // A outra execução foi processada: a sessão de plano começou.
            assert_eq!(kinds(&h, b.id), vec!["plan_started"]);
            let failed: Vec<_> = kinds(&h, a.id)
                .into_iter()
                .filter(|k| k == "cycle_failed")
                .collect();
            assert_eq!(failed.len(), 1);
            let e = h.epic_run_cycle_error(a.id).unwrap().unwrap();
            assert_eq!((e.count, e.first_at, e.last_at), (2, T + 1, T + 60_000));
            assert!(h.epic_run_cycle_error(b.id).unwrap().is_none());
        }
        set_state("pendente");
        tick(&hub, &port, T + 120_000).await.unwrap();
        let h = hub.lock();
        assert!(h.epic_run_cycle_error(a.id).unwrap().is_none());
        assert_eq!(
            kinds(&h, a.id).last().map(String::as_str),
            Some("cycle_recovered")
        );
    }

    /// #341: a sessão de plano interrompida (ambiente reiniciado) é retomada,
    /// sem contar tentativa nem abrir outra sessão.
    #[tokio::test]
    async fn sessao_de_plano_interrompida_e_retomada() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        let port = FakePort::default();
        tick(&hub, &port, T).await.unwrap();
        assert_eq!(starts(&port), 1);
        mirror_session(&hub.lock(), "s-plano-1", "interrupted");
        // Fora do ar: espera.
        port.offline.store(true, Ordering::Relaxed);
        tick(&hub, &port, T + 60_000).await.unwrap();
        assert!(port.call_of("session.resume").is_none());
        port.offline.store(false, Ordering::Relaxed);
        tick(&hub, &port, T + 120_000).await.unwrap();
        assert_eq!(
            port.call_of("session.resume").unwrap()["session_id"],
            "s-plano-1"
        );
        let r = hub.lock().epic_run(run.id).unwrap().unwrap();
        assert_eq!(r.plan_session.as_deref(), Some("s-plano-1-r"));
        assert_eq!(starts(&port), 1, "não abriu outra sessão de plano");
        let k = kinds(&hub.lock(), run.id);
        assert!(k.contains(&"plan_revived".to_string()), "{k:?}");
        assert!(!k.contains(&"plan_failed".to_string()), "{k:?}");
        // Retomada recusada: conta como sessão encerrada e abre outra.
        mirror_session(&hub.lock(), "s-plano-1-r", "interrupted");
        *port.resume_error.lock().unwrap() = Some((-32602, "transcript perdido".into()));
        tick(&hub, &port, T + 180_000).await.unwrap();
        tick(&hub, &port, T + 240_000).await.unwrap();
        assert_eq!(starts(&port), 2);
    }

    /// #341: além de `REVIVE_MAX_PER_HOUR` retomadas na hora, a sessão que
    /// cai de novo pede decisão (sem laço de retomadas).
    #[tokio::test]
    async fn retomadas_param_no_limite_da_hora() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = approved(&hub.lock(), pid);
        {
            let h = hub.lock();
            for to in [EpicNodeState::Pronta, EpicNodeState::EmExecucao] {
                h.set_epic_node_state(run.id, 11, to, None, T).unwrap();
            }
            h.update_epic_node(
                run.id,
                11,
                &EpicNodePatch {
                    session_id: Some(Some("s".into())),
                    ..Default::default()
                },
                T,
            )
            .unwrap();
        }
        let port = FakePort::default();
        let mut id = "s".to_string();
        for i in 0..super::plan::REVIVE_MAX_PER_HOUR as i64 {
            mirror_session(&hub.lock(), &id, "interrupted");
            tick(&hub, &port, T + (i + 1) * 60_000).await.unwrap();
            id = format!("{id}-r");
            assert_eq!(
                hub.lock()
                    .epic_node(run.id, 11)
                    .unwrap()
                    .unwrap()
                    .session_id,
                Some(id.clone())
            );
        }
        mirror_session(&hub.lock(), &id, "interrupted");
        let r = tick(&hub, &port, T + 10 * 60_000).await.unwrap();
        assert_eq!(r.decisions, 1);
        assert_eq!(
            hub.lock().epic_node(run.id, 11).unwrap().unwrap().state,
            EpicNodeState::Bloqueada
        );
    }

    #[tokio::test]
    async fn integracao_inicia_a_sessao_do_epico_com_o_corpo_do_pr() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = approved(&hub.lock(), pid);
        {
            let h = hub.lock();
            for n in [11, 12] {
                for to in [
                    EpicNodeState::Pronta,
                    EpicNodeState::EmExecucao,
                    EpicNodeState::Mesclada,
                ] {
                    h.set_epic_node_state(run.id, n, to, None, T).unwrap();
                }
            }
        }
        let port = FakePort::default();
        // Ciclo 1: integrando; ciclo 2: a sessão de integração.
        tick(&hub, &port, T + 1).await.unwrap();
        assert_eq!(
            hub.lock().epic_run(run.id).unwrap().unwrap().status,
            EpicRunStatus::Integrando
        );
        tick(&hub, &port, T + 2).await.unwrap();
        let p = port.call_of("session.start").unwrap();
        assert_eq!(
            (p["gh_number"].as_i64(), p["kind"].as_str()),
            (Some(10), Some("epic"))
        );
        assert_eq!(p["epic_run"]["base"], "wip/10-x");
        let prompt = p["prompt"].as_str().unwrap();
        for l in [
            "Closes #11",
            "Closes #12",
            "Closes #10",
            "Não rode o /code-review",
        ] {
            assert!(prompt.contains(l), "{l}\n{prompt}");
        }
        assert_eq!(
            hub.lock()
                .epic_run(run.id)
                .unwrap()
                .unwrap()
                .integration_session
                .as_deref(),
            Some("s-10")
        );
    }

    /// #444: a original dividida com uma parte ignorada não fecha com o
    /// épico (o escopo dela não foi todo entregue).
    #[tokio::test]
    async fn original_dividida_com_parte_ignorada_nao_fecha() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let node = |n: i64| EpicPlanNodeInput {
            number: n,
            model: Some("sonnet".into()),
            ..Default::default()
        };
        let part = |title: &str| ct_hub_store::EpicProposal {
            kind: "dividir".into(),
            title: title.into(),
            from: Some(12),
            model: Some("haiku".into()),
            position: Some(1),
            reason: "a 12 é grande".into(),
            ..Default::default()
        };
        let run = {
            let h = hub.lock();
            let run = h.create_epic_run(&new_run(pid), T).unwrap();
            h.save_epic_plan_draft(
                run.id,
                &EpicPlanDraft {
                    nodes: vec![node(11), node(12)],
                    proposals: vec![part("Parte A"), part("Parte B")],
                    ..Default::default()
                },
                T,
            )
            .unwrap();
            h.approve_epic_plan(
                run.id,
                &EpicApproval {
                    version: 1,
                    approved_by: "fulano".into(),
                    max_parallel: 2,
                    code_review: false,
                    fingerprints: Default::default(),
                },
                T,
            )
            .unwrap();
            h.resolve_epic_proposal(run.id, 1, 0, Ok(40), T).unwrap();
            h.ignore_pending_epic_proposals(run.id).unwrap();
            for n in [11, 40] {
                h.set_epic_node_state(run.id, n, EpicNodeState::Mesclada, None, T)
                    .unwrap();
            }
            run
        };
        let port = FakePort::default();
        tick(&hub, &port, T + 1).await.unwrap();
        assert_eq!(status_of(&hub, &run), EpicRunStatus::Integrando);
        tick(&hub, &port, T + 2).await.unwrap();
        let p = port.call_of("session.start").unwrap();
        let prompt = p["prompt"].as_str().unwrap();
        for l in ["Closes #11", "Closes #40", "Closes #10"] {
            assert!(prompt.contains(l), "{l}\n{prompt}");
        }
        assert!(!prompt.contains("Closes #12"), "{prompt}");
    }

    /// #444, no ciclo real: a parte da 12 dividida ainda sem issue segura a
    /// integração e, passado o prazo, vira `proposta_falhou`; criada (#40),
    /// o pedido fecha, a parte inicia quando a 11 está mesclada; com tudo
    /// mesclado, a sub-issue aberta #13 fora do plano vira pedido e segura a
    /// integração até a resposta; o PR do épico fecha a original dividida.
    #[tokio::test]
    async fn proposta_e_sub_issue_fora_do_plano_seguram_a_integracao() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let node = |n: i64| EpicPlanNodeInput {
            number: n,
            model: Some("sonnet".into()),
            ..Default::default()
        };
        let run = {
            let h = hub.lock();
            let run = h.create_epic_run(&new_run(pid), T).unwrap();
            h.save_epic_plan_draft(
                run.id,
                &EpicPlanDraft {
                    nodes: vec![node(11), node(12)],
                    proposals: vec![ct_hub_store::EpicProposal {
                        kind: "dividir".into(),
                        title: "Parte".into(),
                        from: Some(12),
                        model: Some("haiku".into()),
                        effort: Some("low".into()),
                        position: Some(1),
                        reason: "a 12 é grande".into(),
                        blocked_by: vec![ct_hub_store::EpicProposalBlocker {
                            number: Some(11),
                            reason: "usa a 11".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                T,
            )
            .unwrap();
            h.approve_epic_plan(
                run.id,
                &EpicApproval {
                    version: 1,
                    approved_by: "fulano".into(),
                    max_parallel: 2,
                    code_review: false,
                    fingerprints: Default::default(),
                },
                T,
            )
            .unwrap();
            for to in [
                EpicNodeState::Pronta,
                EpicNodeState::EmExecucao,
                EpicNodeState::Mesclada,
            ] {
                h.set_epic_node_state(run.id, 11, to, None, T).unwrap();
            }
            run
        };
        let pending = |hub: &SharedHub| -> Vec<(Option<i64>, EpicDecisionOrigin)> {
            hub.lock()
                .epic_decisions(run.id, true)
                .unwrap()
                .into_iter()
                .map(|d| (d.number, d.origin))
                .collect()
        };
        let port = FakePort::default();
        tick(&hub, &port, T + 1).await.unwrap();
        assert_eq!(status_of(&hub, &run), EpicRunStatus::Executando);
        assert!(pending(&hub).is_empty());
        assert!(port.call_of("session.start").is_none());
        tick(&hub, &port, T + plan::PROPOSAL_GRACE_MS)
            .await
            .unwrap();
        assert_eq!(
            pending(&hub),
            vec![(None, EpicDecisionOrigin::PropostaFalhou)]
        );
        // Criada como #40; o espelho traz a 40 e uma sub-issue nova, a 13.
        let t = T + plan::PROPOSAL_GRACE_MS + 1;
        {
            let h = hub.lock();
            h.resolve_epic_proposal(run.id, 1, 0, Ok(40), t).unwrap();
            h.apply_github(
                &GithubSnapshot {
                    project_id: pid,
                    issues: [10, 11, 12, 13, 40]
                        .into_iter()
                        .map(|n| issue(n, (n != 10).then_some(10)))
                        .collect(),
                    ..Default::default()
                },
                "env-a",
            )
            .unwrap();
        }
        tick(&hub, &port, t).await.unwrap();
        // O pedido da proposta fecha (nenhuma pendente). A 12 dividida não
        // conta como fora do plano; a 13 vira pedido.
        assert_eq!(
            pending(&hub),
            vec![(Some(13), EpicDecisionOrigin::IssueForaDoPlano)]
        );
        tick(&hub, &port, t + 1).await.unwrap();
        let p = port.call_of("session.start").unwrap();
        assert_eq!(
            (
                p["gh_number"].as_i64(),
                p["model"].as_str(),
                p["effort"].as_str()
            ),
            (Some(40), Some("haiku"), Some("low"))
        );
        // Tudo mesclado: a 13 segura a integração até a resposta.
        {
            let h = hub.lock();
            h.set_epic_node_state(run.id, 40, EpicNodeState::Mesclada, None, t)
                .unwrap();
        }
        tick(&hub, &port, t + 2).await.unwrap();
        assert_eq!(status_of(&hub, &run), EpicRunStatus::Executando);
        let d = hub.lock().epic_decisions(run.id, true).unwrap().remove(0);
        hub.lock()
            .answer_epic_decision(d.id, "ignorar", "fulano", t + 3)
            .unwrap();
        tick(&hub, &port, t + 4).await.unwrap();
        assert_eq!(status_of(&hub, &run), EpicRunStatus::Integrando);
        tick(&hub, &port, t + 5).await.unwrap();
        let p = port
            .calls
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(m, p)| m == "session.start" && p["gh_number"] == 10)
            .map(|(_, p)| p.clone())
            .unwrap();
        let prompt = p["prompt"].as_str().unwrap();
        for l in ["Closes #11", "Closes #40", "Closes #12", "Closes #10"] {
            assert!(prompt.contains(l), "{l}\n{prompt}");
        }
        assert!(!prompt.contains("Closes #13"), "{prompt}");
        let k = kinds(&hub.lock(), run.id);
        assert!(k.contains(&"decided".to_string()), "{k:?}");
    }

    /// O espelho com o PR `number` do épico (`wip/10-x` → `develop`).
    fn epic_pr_in_mirror(h: &Hub, pid: i64, number: i64, state: PrState) {
        let wi = h
            .find_work_item("acme", "acme-web", 10)
            .unwrap()
            .unwrap()
            .id;
        h.apply_github(
            &GithubSnapshot {
                project_id: pid,
                issues: vec![issue(10, None), issue(11, Some(10)), issue(12, Some(10))],
                prs: vec![ct_ledger::PrRow {
                    number,
                    work_item_id: wi,
                    head: "wip/10-x".into(),
                    base: "develop".into(),
                    state,
                    url: String::new(),
                    updated_at: 1,
                    head_sha: None,
                }],
                ..Default::default()
            },
            "env-a",
        )
        .unwrap();
    }

    fn all_merged(h: &Hub, run: &EpicRun) {
        for n in [11, 12] {
            for to in [
                EpicNodeState::Pronta,
                EpicNodeState::EmExecucao,
                EpicNodeState::Mesclada,
            ] {
                h.set_epic_node_state(run.id, n, to, None, T).unwrap();
            }
        }
    }

    fn status_of(hub: &SharedHub, run: &EpicRun) -> EpicRunStatus {
        hub.lock().epic_run(run.id).unwrap().unwrap().status
    }

    /// #396: a execução 2 de um épico cujo PR de integração (#20) já foi
    /// mesclado na execução 1 não conclui por ele: abre a própria sessão de
    /// integração, espera o próprio PR e só conclui depois de encerrar a
    /// sessão.
    #[tokio::test]
    async fn execucao_nova_nao_conclui_pelo_pr_antigo_do_epico() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        epic_pr_in_mirror(&hub.lock(), pid, 20, PrState::Merged);
        let run = approved(&hub.lock(), pid);
        assert_eq!(run.integration_pr_floor, Some(20));
        all_merged(&hub.lock(), &run);
        let port = FakePort::default();
        tick(&hub, &port, T + 1).await.unwrap();
        tick(&hub, &port, T + 2).await.unwrap();
        tick(&hub, &port, T + 3).await.unwrap();
        assert_eq!(status_of(&hub, &run), EpicRunStatus::Integrando);
        let p = port.call_of("session.start").unwrap();
        assert_eq!(p["kind"], "epic");
        // O PR desta execução abre e é mesclado.
        epic_pr_in_mirror(&hub.lock(), pid, 30, PrState::Open);
        tick(&hub, &port, T + 4).await.unwrap();
        assert_eq!(status_of(&hub, &run), EpicRunStatus::AguardandoMerge);
        epic_pr_in_mirror(&hub.lock(), pid, 30, PrState::Merged);
        tick(&hub, &port, T + 5).await.unwrap();
        assert_eq!(status_of(&hub, &run), EpicRunStatus::AguardandoMerge);
        assert_eq!(port.call_of("session.kill").unwrap()["session_id"], "s-10");
        tick(&hub, &port, T + 6).await.unwrap();
        assert_eq!(status_of(&hub, &run), EpicRunStatus::Concluido);
        let ev = hub.lock().epic_run_events(run.id, 0, 100).unwrap();
        let at = |f: &dyn Fn(&EpicRunEvent) -> bool| ev.iter().position(f).unwrap();
        let started = at(&|e| e.kind == "integration_started");
        let ended = at(&|e| e.kind == "integration_ended");
        let done = at(&|e| e.kind == "status" && e.reason.as_deref() == Some("concluido"));
        assert!(started < ended && ended < done, "{ev:?}");
        assert!(ev[done].message.contains("PR #30"), "{}", ev[done].message);
    }

    /// Execução anterior à coluna do piso (nula): o PR mesclado conclui como
    /// antes, sem travar a execução que já esperava o merge.
    #[tokio::test]
    async fn execucao_sem_piso_conclui_pelo_pr_mesclado() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = approved(&hub.lock(), pid);
        assert_eq!(run.integration_pr_floor, None);
        all_merged(&hub.lock(), &run);
        epic_pr_in_mirror(&hub.lock(), pid, 20, PrState::Merged);
        let port = FakePort::default();
        tick(&hub, &port, T + 1).await.unwrap();
        tick(&hub, &port, T + 2).await.unwrap();
        assert_eq!(status_of(&hub, &run), EpicRunStatus::Concluido);
        assert!(port.call_of("session.start").is_none());
    }

    fn prepare_count(port: &FakePort) -> usize {
        port.methods()
            .iter()
            .filter(|m| *m == "epic_run.prepare")
            .count()
    }

    /// #396: a execução nova de um épico com `wip` registrada passa pela
    /// preparação antes do plano (ambiente 2.33): o hub avisa que o PR do
    /// épico já foi mesclado, e o `wip_ready` diz qual foi o caso. Uma vez
    /// por execução.
    #[tokio::test]
    async fn execucao_nova_confere_a_wip_registrada_antes_do_plano() {
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        epic_pr_in_mirror(&hub.lock(), pid, 20, PrState::Merged);
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        let port = FakePort {
            protocol: Some("2.33"),
            ..Default::default()
        };
        *port.prepare.lock().unwrap() = Some(json!({
            "branch": "wip/10-x",
            "published": "recreated",
            "aligned": "up_to_date",
            "conflict_files": [],
        }));
        tick(&hub, &port, T).await.unwrap();
        let p = port.call_of("epic_run.prepare").unwrap();
        assert_eq!(p["integrated"], true);
        assert_eq!(
            kinds(&hub.lock(), run.id),
            vec!["wip_ready", "plan_started"]
        );
        let ev = hub.lock().epic_run_events(run.id, 0, 10).unwrap();
        assert!(
            ev[0].message.contains("criada de novo"),
            "{}",
            ev[0].message
        );
        tick(&hub, &port, T + 60_000).await.unwrap();
        assert_eq!(prepare_count(&port), 1);

        // Ambiente anterior ao 2.33: segue com a wip registrada, sem conferir.
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let pid = setup(&hub.lock());
        let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
        let port = FakePort::default();
        tick(&hub, &port, T).await.unwrap();
        assert_eq!(prepare_count(&port), 0);
        assert_eq!(kinds(&hub.lock(), run.id), vec!["plan_started"]);
    }

    /// #396: a `wip` atrás da base com conflito segura o plano num pedido
    /// `wip_conflito`; `conferir_de_novo` prepara outra vez e `seguir`
    /// libera a `wip` como está.
    #[tokio::test]
    async fn conflito_da_wip_com_a_base_pede_decisao_antes_do_plano() {
        for answer in ["conferir_de_novo", "seguir"] {
            let hub = SharedHub::new(Hub::open_in_memory().unwrap());
            let pid = setup(&hub.lock());
            let run = hub.lock().create_epic_run(&new_run(pid), T).unwrap();
            let port = FakePort {
                protocol: Some("2.33"),
                ..Default::default()
            };
            *port.prepare.lock().unwrap() = Some(json!({
                "branch": "wip/10-x",
                "published": "existing",
                "aligned": "conflict",
                "conflict_files": ["app.txt"],
            }));
            let r = tick(&hub, &port, T).await.unwrap();
            assert_eq!(r.decisions, 1);
            let d = hub.lock().epic_decisions(run.id, true).unwrap();
            assert_eq!(d.len(), 1);
            assert_eq!(d[0].origin, EpicDecisionOrigin::WipConflito);
            assert!(d[0].text.contains("app.txt"), "{}", d[0].text);
            assert_eq!(starts(&port), 0);
            // Pendente: nem prepara de novo nem planeja.
            tick(&hub, &port, T + 60_000).await.unwrap();
            assert_eq!((prepare_count(&port), starts(&port)), (1, 0));
            hub.lock()
                .answer_epic_decision(d[0].id, answer, "fulano", T + 1)
                .unwrap();
            *port.prepare.lock().unwrap() = Some(json!({
                "branch": "wip/10-x",
                "published": "existing",
                "aligned": "updated",
                "conflict_files": [],
            }));
            tick(&hub, &port, T + 120_000).await.unwrap();
            let expected = if answer == "seguir" { 1 } else { 2 };
            assert_eq!(prepare_count(&port), expected, "{answer}");
            assert_eq!(starts(&port), 1, "{answer}");
            let ev = hub.lock().epic_run_events(run.id, 0, 20).unwrap();
            let ready = ev.iter().find(|e| e.kind == "wip_ready").unwrap();
            let text = if answer == "seguir" {
                "mantida"
            } else {
                "foi trazida"
            };
            assert!(ready.message.contains(text), "{answer}: {}", ready.message);
        }
    }
}
