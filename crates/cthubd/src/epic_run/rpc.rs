//! `hub.epic_run.*` (#298): disparo, aprovação do plano, controle e
//! acompanhamento das execuções de épico, e as respostas aos pedidos de
//! decisão. O app desktop e a UI web chamam igual.

use crate::autopilot::runner::{info_protocol, EnvPort, HubPort};
use crate::HubState;
use ct_core::{EpicDecisionOrigin, EpicNodeState, EpicRunStatus, PrState};
use ct_http::rpc::{i64_param, invalid, str_param, RpcResult};
use ct_http::sync::{CHANNEL_ENV_OFFLINE, CHANNEL_TIMEOUT};
use ct_hub_store::{
    EpicApproval, EpicDecision, EpicNode, EpicNodePatch, EpicPlan, EpicProposal, EpicRun,
    EpicRunEvent, EpicRunLog, Hub, NewEpicRun,
};
use ct_ledger::LedgerError;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Resposta de `hub.epic_run.status`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicRunView {
    pub run: EpicRun,
    /// A versão mais recente do plano (rascunho ou aprovada).
    pub plan: Option<EpicPlan>,
    /// A versão aprovada em vigor, quando o mais recente é outro rascunho.
    pub approved: Option<EpicPlan>,
    /// O rascunho com as propostas aplicadas (#444): o que a aprovação
    /// congela, com os nós provisórios das propostas (números negativos,
    /// `ct_hub_store::proposal_slot`). `None` fora do rascunho.
    #[serde(default)]
    pub preview: Option<EpicPlan>,
    pub nodes: Vec<EpicNode>,
    /// Os pedidos de decisão, do mais antigo ao mais novo.
    pub decisions: Vec<EpicDecision>,
    /// Os 100 eventos mais recentes, do mais antigo ao mais novo.
    pub events: Vec<EpicRunEvent>,
    /// Título das sub-issues no espelho, por número.
    pub titles: BTreeMap<i64, String>,
    /// Último ciclo do motor (ms).
    pub last_tick_at: Option<i64>,
    /// O PR do épico (`wip` → base), do espelho: o aberto ou, sem ele, o
    /// mais recente (#341). `None` = ainda não aberto.
    #[serde(default)]
    pub epic_pr: Option<ct_ledger::PrRow>,
    /// Log do motor (#395): os avisos e erros do ciclo desta execução, da
    /// linha mais nova à mais antiga (até 50).
    #[serde(default)]
    pub log: Vec<EpicRunLog>,
    /// O erro ativo do ciclo: o motor não avança. `None` = o ciclo passa.
    #[serde(default)]
    pub cycle_error: Option<EpicRunLog>,
    /// Os bloqueantes fora do épico citados no plano em vigor (#441), com
    /// o estado de prontidão do motor, o título e o épico-pai do espelho.
    #[serde(default)]
    pub external: Vec<ct_hub_store::EpicExternalBlocker>,
    /// Com a execução `executando`, os bloqueantes fora do épico que a
    /// seguram: nada mais anda sem eles (#441). Vazio = não está parada
    /// por isso.
    #[serde(default)]
    pub external_stop: Vec<i64>,
}

fn ledger(e: LedgerError) -> (i64, String) {
    match e {
        LedgerError::Invalid(m) | LedgerError::Conflict(m) => invalid(m),
        LedgerError::NotFound(what, id) => (-32004, format!("{what} não encontrado: {id}")),
        e => (-32000, e.to_string()),
    }
}

/// O ambiente do disparo (#400), parte local: conhecido, com o projeto
/// atribuído e com o canal aberto. Devolve o nome do ambiente. O protocolo
/// vem de [`check_protocol`], que fala com o ambiente.
fn check_env(
    st: &HubState,
    h: &Hub,
    project: &ct_hub_store::HubProject,
    env_id: &str,
) -> Result<String, (i64, String)> {
    let envs = h.list_envs().map_err(ledger)?;
    let Some(env) = envs.iter().find(|e| e.env_id == env_id) else {
        return Err(invalid(format!("ambiente desconhecido: {env_id}")));
    };
    let assigned = h
        .project_assignments(project.id)
        .map_err(ledger)?
        .iter()
        .any(|a| a.env_id == env_id);
    if !assigned {
        return Err(invalid(format!(
            "o projeto {}/{} não está atribuído ao ambiente {}: atribua-o antes de executar o épico",
            project.gh_owner, project.gh_repo, env.name
        )));
    }
    if !st.channels.is_online(env_id) {
        return Err(invalid(format!(
            "o ambiente {} está offline: espere o canal reabrir ou escolha outro",
            env.name
        )));
    }
    Ok(env.name.clone())
}

/// O protocolo RPC do ambiente (#416), pelo `env.info`, o mesmo que o motor
/// usa a cada ciclo. `HubEnv.protocol` não serve: guarda o protocolo de
/// sync do handshake, de outra numeração. A mensagem distingue o canal
/// fora do ar, a resposta que não veio no prazo e o erro do ambiente (um
/// ctowerd antigo, sem o método): esperar só ajuda no primeiro caso.
async fn check_protocol(port: &dyn EnvPort, env_id: &str, name: &str) -> Result<(), (i64, String)> {
    let info = match port.call(env_id.to_string(), "env.info", json!({})).await {
        Ok(v) => v,
        Err((code, _)) if code == CHANNEL_ENV_OFFLINE => {
            return Err(invalid(format!(
                "o ambiente {name} está offline: espere o canal reabrir ou escolha outro"
            )));
        }
        Err((code, _)) if code == CHANNEL_TIMEOUT => {
            return Err(invalid(format!(
                "o ambiente {name} não respondeu ao env.info a tempo: tente de novo ou \
                 escolha outro"
            )));
        }
        Err((_, msg)) => {
            return Err(invalid(format!(
                "o ambiente {name} não informou a versão pelo env.info ({msg}): atualize-o \
                 para a sessão de plano"
            )));
        }
    };
    let protocol = info_protocol(&info);
    if protocol < super::runner::PLAN_PROTOCOL {
        return Err(invalid(format!(
            "o ambiente {name} está desatualizado (anterior ao protocolo {}.{}): atualize-o \
             para a sessão de plano",
            super::runner::PLAN_PROTOCOL.0,
            super::runner::PLAN_PROTOCOL.1
        )));
    }
    Ok(())
}

/// O épico precisa ter sub-issues no espelho do hub.
fn check_sub_issues(
    h: &Hub,
    project: &ct_hub_store::HubProject,
    epic: i64,
) -> Result<(), (i64, String)> {
    if h.epic_sub_issues(project.id, epic)
        .map_err(ledger)?
        .is_empty()
    {
        return Err(invalid(format!(
            "{}: sem sub-issues no espelho do hub",
            project.item_ref(epic)
        )));
    }
    Ok(())
}

/// Antes de criar a execução: os parâmetros e a parte local do ambiente (os
/// baratos primeiro, para um erro deles não esperar o ambiente) e, por
/// último, o protocolo pelo `env.info`. O ambiente pode mudar entre esta
/// conferência e a criação da execução (o canal cai, o ambiente é trocado
/// por um mais antigo): aí a execução nasce e o motor a recusa no primeiro
/// ciclo (`env_outdated`), como já recusava antes. A parte local roda de
/// novo sob o lock da criação, para a atribuição e o canal valerem nela.
async fn precheck_start(st: &HubState, p: &Value) -> Result<(), (i64, String)> {
    let owner = str_param(p, "owner")?.to_string();
    let repo = str_param(p, "repo")?.to_string();
    let epic = i64_param(p, "epic")?;
    let env_id = str_param(p, "env_id")?.to_string();
    let (st2, env2) = (st.clone(), env_id.clone());
    let name = tokio::task::spawn_blocking(move || {
        let h = st2.hub.lock();
        let project = h
            .find_project(&owner, &repo)
            .map_err(ledger)?
            .ok_or_else(|| invalid(format!("projeto {owner}/{repo} não está no hub")))?;
        let name = check_env(&st2, &h, &project, &env2)?;
        check_sub_issues(&h, &project, epic)?;
        Ok::<_, (i64, String)>(name)
    })
    .await
    .map_err(|e| (-32603, e.to_string()))??;
    check_protocol(&HubPort(st.clone()), &env_id, &name).await
}

fn run_of(h: &Hub, p: &Value) -> Result<EpicRun, (i64, String)> {
    let id = i64_param(p, "run_id")?;
    h.epic_run(id)
        .map_err(ledger)?
        .ok_or_else(|| (-32004, format!("execução de épico não encontrada: {id}")))
}

fn opt_str(p: &Value, k: &str) -> Result<Option<String>, (i64, String)> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.trim().to_string())),
        Some(_) => Err(invalid(format!("{k} deve ser texto ou null"))),
    }
}

fn opt_u32(p: &Value, k: &str) -> Result<Option<u32>, (i64, String)> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| invalid(format!("{k} deve ser um inteiro positivo"))),
    }
}

/// O estado da execução para a UI.
pub fn view(h: &Hub, run: EpicRun, last_tick_at: Option<i64>) -> ct_ledger::Result<EpicRunView> {
    let plan = h.latest_epic_plan(run.id)?;
    let approved = match (run.plan_version, &plan) {
        (Some(v), Some(p)) if p.version != v => h.epic_plan(run.id, v)?,
        _ => None,
    };
    let preview = plan
        .as_ref()
        .filter(|p| p.state == ct_core::EpicPlanState::Rascunho)
        .map(|p| {
            let (nodes, edges) =
                ct_hub_store::apply_epic_proposals(&p.nodes, &p.edges, &p.proposals);
            EpicPlan {
                nodes,
                edges,
                ..p.clone()
            }
        });
    let project = h.find_project(&run.owner, &run.repo)?;
    let titles = match &project {
        Some(p) => h
            .list_issues(p.id)?
            .into_iter()
            .filter(|i| i.parent_number == Some(run.epic) || i.gh_number == run.epic)
            .map(|i| (i.gh_number, i.title))
            .collect(),
        None => BTreeMap::new(),
    };
    let epic_pr = match (&project, h.find_work_item(&run.owner, &run.repo, run.epic)?) {
        (Some(p), Some(w)) => match w.branch.as_deref() {
            Some(wip) => {
                let mut prs: Vec<_> = h
                    .prs_for_work_item(w.id)?
                    .into_iter()
                    .filter(|pr| pr.head == wip && pr.base == p.base_branch)
                    .collect();
                prs.sort_by_key(|pr| (pr.state == PrState::Open, pr.number));
                prs.pop()
            }
            None => None,
        },
        _ => None,
    };
    let nodes = h.epic_nodes(run.id)?;
    let (external, external_stop) = match (&project, approved.as_ref().or(plan.as_ref())) {
        (Some(p), Some(pl)) => {
            let stop = if run.status == EpicRunStatus::Executando {
                h.epic_external_stop(p, pl, &nodes)?
            } else {
                Vec::new()
            };
            (h.epic_external_blockers(p, pl)?, stop)
        }
        _ => (Vec::new(), Vec::new()),
    };
    Ok(EpicRunView {
        external,
        external_stop,
        nodes,
        decisions: h.epic_decisions(run.id, false)?,
        events: h.epic_run_events_tail(run.id, 100)?,
        log: h.epic_run_log(run.id, 50)?,
        cycle_error: h.epic_run_cycle_error(run.id)?,
        plan,
        approved,
        preview,
        titles,
        last_tick_at,
        epic_pr,
        run,
    })
}

/// O status para onde a execução volta: a integração com todos os nós do
/// plano em vigor mesclados (o provisório de uma proposta sem issue nunca
/// está, #444) e nenhuma sub-issue aberta do épico fora do plano.
fn back_status(h: &Hub, run: &EpicRun) -> ct_ledger::Result<EpicRunStatus> {
    let nodes: BTreeMap<i64, EpicNodeState> = h
        .epic_nodes(run.id)?
        .into_iter()
        .map(|n| (n.number, n.state))
        .collect();
    let planned: Vec<i64> = match run.plan_version {
        Some(v) => h
            .epic_plan(run.id, v)?
            .map(|p| p.nodes.into_iter().map(|n| n.number).collect())
            .unwrap_or_default(),
        None => vec![],
    };
    let all = !planned.is_empty()
        && planned
            .iter()
            .all(|n| nodes.get(n) == Some(&EpicNodeState::Mesclada));
    Ok(if all && h.epic_outside_plan(run.id)?.is_empty() {
        EpicRunStatus::Integrando
    } else {
        EpicRunStatus::Executando
    })
}

fn event(h: &Hub, run: &EpicRun, kind: &str, number: Option<i64>, message: String) {
    let _ = h.add_epic_run_event(&EpicRunEvent {
        run_id: run.id,
        at: ct_core::now_ms(),
        kind: kind.into(),
        number,
        message,
        ..Default::default()
    });
}

/// Sessões vivas dirigidas pelo motor numa execução: (nó, sessão).
fn live_sessions(h: &Hub, run: &EpicRun) -> ct_ledger::Result<Vec<(i64, String)>> {
    let mut out = Vec::new();
    for n in h.epic_nodes(run.id)? {
        let Some(id) = n.session_id.clone() else {
            continue;
        };
        if matches!(n.state, EpicNodeState::EmExecucao | EpicNodeState::EmPr)
            && h.epic_session_info(&id)?.is_some_and(|i| i.state.is_live())
        {
            out.push((n.number, id));
        }
    }
    Ok(out)
}

/// `hub.epic_run.*`. `web` = vindo do `/web/ws`.
pub(crate) async fn call(st: &HubState, method: &str, p: Value, web: bool) -> RpcResult {
    let now = ct_core::now_ms();
    let started_by = if web { "web" } else { "desktop" };
    // Os que falam com o ambiente agora: interromper, cancelar e reiniciar.
    match method {
        "hub.epic_run.interrupt" => return interrupt(st, &p, now).await,
        "hub.epic_run.cancel" => return cancel(st, &p, now).await,
        "hub.epic_run.decide" => return decide(st, &p, started_by, now).await,
        // O protocolo vem do `env.info` (#416): assíncrono, fora do lock.
        "hub.epic_run.start" => precheck_start(st, &p).await?,
        _ => {}
    }
    let (st2, method2) = (st.clone(), method.to_string());
    let (v, changed) =
        tokio::task::spawn_blocking(move || -> Result<(Value, bool), (i64, String)> {
            let h = st2.hub.lock();
            let last = st2.epic_runs.last_tick_at();
            match method2.as_str() {
                "hub.epic_run.list" => {
                    let runs = match (opt_str(&p, "owner")?, opt_str(&p, "repo")?) {
                        (Some(o), Some(r)) => {
                            let pid = h
                                .find_project(&o, &r)
                                .map_err(ledger)?
                                .ok_or_else(|| invalid(format!("projeto {o}/{r} não está no hub")))?
                                .id;
                            let epic = i64_param(&p, "epic")?;
                            h.epic_runs(pid, epic).map_err(ledger)?
                        }
                        // Com `ended_since` (ms), também as encerradas desde
                        // então: o histórico do índice (#341).
                        _ => match p.get("ended_since").and_then(Value::as_i64) {
                            Some(since) => h.epic_runs_with_history(since).map_err(ledger)?,
                            None => h.active_epic_runs().map_err(ledger)?,
                        },
                    };
                    Ok((json!(runs), false))
                }
                "hub.epic_run.status" => {
                    let run = run_of(&h, &p)?;
                    Ok((json!(view(&h, run, last).map_err(ledger)?), false))
                }
                "hub.epic_run.events" => {
                    let run = run_of(&h, &p)?;
                    let after = p.get("after").and_then(Value::as_i64).unwrap_or(0);
                    let limit = p
                        .get("limit")
                        .and_then(Value::as_u64)
                        .unwrap_or(200)
                        .min(1000);
                    Ok((
                        json!(h
                            .epic_run_events(run.id, after, limit as usize)
                            .map_err(ledger)?),
                        false,
                    ))
                }
                "hub.epic_run.start" => {
                    let owner = str_param(&p, "owner")?;
                    let repo = str_param(&p, "repo")?;
                    let epic = i64_param(&p, "epic")?;
                    let env_id = str_param(&p, "env_id")?.to_string();
                    let project =
                        h.find_project(owner, repo)
                            .map_err(ledger)?
                            .ok_or_else(|| {
                                invalid(format!("projeto {owner}/{repo} não está no hub"))
                            })?;
                    // O protocolo já foi conferido em `precheck_start`.
                    check_env(&st2, &h, &project, &env_id)?;
                    check_sub_issues(&h, &project, epic)?;
                    // Sem a `wip`, o motor pede ao ambiente que a crie
                    // antes da sessão de plano (#341).
                    let run = h
                        .create_epic_run(
                            &NewEpicRun {
                                project_id: project.id,
                                epic,
                                env_id,
                                started_by: started_by.into(),
                                max_parallel: opt_u32(&p, "max_parallel")?,
                                plan_model: opt_str(&p, "plan_model")?,
                                plan_effort: opt_str(&p, "plan_effort")?,
                            },
                            now,
                        )
                        .map_err(ledger)?;
                    event(
                        &h,
                        &run,
                        "created",
                        None,
                        format!("execução disparada ({started_by})"),
                    );
                    Ok((json!(run), true))
                }
                "hub.epic_run.approve" => {
                    let run = run_of(&h, &p)?;
                    let version = i64_param(&p, "version")?;
                    let project = h
                        .find_project(&run.owner, &run.repo)
                        .map_err(ledger)?
                        .ok_or_else(|| invalid("projeto da execução não está no hub"))?;
                    // Impressão digital de cada sub-issue agora, congelada.
                    let issues = h.list_issues(project.id).map_err(ledger)?;
                    let mut fingerprints = BTreeMap::new();
                    for i in &issues {
                        let prio = h
                            .find_work_item(&run.owner, &run.repo, i.gh_number)
                            .map_err(ledger)?
                            .and_then(|w| w.priority);
                        // Sem o hash do corpo no espelho (anterior à coluna), sem
                        // impressão: o motor a grava quando o sync a trouxer.
                        if let Some(fp) = ct_hub_store::epic_issue_fingerprint(
                            &i.title,
                            i.body_hash.as_deref(),
                            prio.map(|p| p.as_str()),
                            &i.labels,
                        ) {
                            fingerprints.insert(i.gh_number, fp);
                        }
                    }
                    let code_review = match p.get("code_review") {
                        None | Some(Value::Null) => run.code_review,
                        Some(Value::Bool(b)) => *b,
                        Some(_) => return Err(invalid("code_review deve ser true ou false")),
                    };
                    let run = h
                        .approve_epic_plan(
                            run.id,
                            &EpicApproval {
                                version,
                                approved_by: started_by.into(),
                                max_parallel: opt_u32(&p, "max_parallel")?
                                    .unwrap_or(run.max_parallel),
                                code_review,
                                fingerprints,
                            },
                            now,
                        )
                        .map_err(ledger)?;
                    event(
                        &h,
                        &run,
                        "plan_approved",
                        None,
                        format!(
                            "plano v{version} aprovado (paralelismo {}, /code-review {})",
                            run.max_parallel,
                            if run.code_review {
                                "ligado"
                            } else {
                                "desligado"
                            }
                        ),
                    );
                    Ok((json!(run), true))
                }
                "hub.epic_run.replan" => {
                    let run = run_of(&h, &p)?;
                    let reason = opt_str(&p, "reason")?;
                    let to = if run.plan_version.is_none() {
                        EpicRunStatus::Planejando
                    } else {
                        EpicRunStatus::Replanejando
                    };
                    let run = h
                        .set_epic_run_status(run.id, to, None, None, now)
                        .map_err(ledger)?;
                    event(
                        &h,
                        &run,
                        "replan_requested",
                        None,
                        match reason {
                            Some(r) => format!("outro plano pedido: {r}"),
                            None => "outro plano pedido".into(),
                        },
                    );
                    Ok((json!(run), true))
                }
                "hub.epic_run.pause" => {
                    let run = run_of(&h, &p)?;
                    let reason = opt_str(&p, "reason")?;
                    let run = h
                        .set_epic_run_status(
                            run.id,
                            EpicRunStatus::Pausado,
                            Some(reason.as_deref().unwrap_or("pausa manual")),
                            None,
                            now,
                        )
                        .map_err(ledger)?;
                    event(
                        &h,
                        &run,
                        "paused",
                        None,
                        "pausada: nada novo inicia, e as sessões estacionam ao fim do turno".into(),
                    );
                    Ok((json!(run), true))
                }
                "hub.epic_run.resume" => {
                    let run = run_of(&h, &p)?;
                    if !matches!(
                        run.status,
                        EpicRunStatus::Pausado | EpicRunStatus::Estacionado
                    ) {
                        return Err(invalid(format!(
                            "a execução não está pausada ({})",
                            run.status
                        )));
                    }
                    let to = back_status(&h, &run).map_err(ledger)?;
                    let run = h
                        .set_epic_run_status(run.id, to, None, None, now)
                        .map_err(ledger)?;
                    event(
                        &h,
                        &run,
                        "unpaused",
                        None,
                        "retomada pelo desenvolvedor".into(),
                    );
                    Ok((json!(run), true))
                }
                "hub.epic_run.set_parallel" => {
                    let run = run_of(&h, &p)?;
                    let n = opt_u32(&p, "max_parallel")?
                        .ok_or_else(|| invalid("parâmetro obrigatório: max_parallel"))?;
                    let run = h.set_epic_run_parallel(run.id, n, now).map_err(ledger)?;
                    event(&h, &run, "parallel_set", None, format!("paralelismo: {n}"));
                    Ok((json!(run), true))
                }
                "hub.epic_run.set_code_review" => {
                    let run = run_of(&h, &p)?;
                    let on = p
                        .get("code_review")
                        .and_then(Value::as_bool)
                        .ok_or_else(|| {
                            invalid("parâmetro obrigatório: code_review (true ou false)")
                        })?;
                    let run = h
                        .set_epic_run_code_review(run.id, on, now)
                        .map_err(ledger)?;
                    event(
                        &h,
                        &run,
                        "code_review_set",
                        None,
                        format!(
                            "/code-review na integração: {}",
                            if on { "ligado" } else { "desligado" }
                        ),
                    );
                    Ok((json!(run), true))
                }
                "hub.epic_run.set_node" => {
                    let run = run_of(&h, &p)?;
                    let n = i64_param(&p, "number")?;
                    let agent = ct_hub_store::IssueAgent {
                        model: opt_str(&p, "model")?,
                        effort: opt_str(&p, "effort")?,
                    };
                    let plan = h
                        .set_epic_plan_node_agent(run.id, n, &agent)
                        .map_err(ledger)?;
                    Ok((json!(plan), true))
                }
                "hub.epic_run.handback" => {
                    let run = run_of(&h, &p)?;
                    let n = i64_param(&p, "number")?;
                    let node = h.restore_epic_node(run.id, n, now).map_err(ledger)?;
                    // O pedido de merge sai de novo (#341): o anterior pode ter
                    // caído num diálogo que o desenvolvedor acabou de fechar.
                    if let Some(w) = h.find_work_item(&run.owner, &run.repo, n).map_err(ledger)? {
                        h.forget_close_merge(w.id).map_err(ledger)?;
                    }
                    event(
                        &h,
                        &run,
                        "handback",
                        Some(n),
                        format!("#{n} devolvida ao motor ({})", node.state),
                    );
                    Ok((json!(node), true))
                }
                m => Err((-32601, format!("método desconhecido: {m}"))),
            }
        })
        .await
        .map_err(|e| (-32603, e.to_string()))??;
    // Propostas da versão aprovada (#300, #444): viram sub-issues do épico
    // e trocam o número provisório no plano em vigor.
    if method == "hub.epic_run.approve" {
        if let Some(id) = v.get("id").and_then(Value::as_i64) {
            create_with_github(st, id).await;
        }
    }
    if changed {
        st.epic_runs_changed();
        st.epic_runs.kick();
    }
    Ok(v)
}

/// Uma criação de propostas por vez no hub (#444): a aprovação e o "tentar
/// de novo" não criam a mesma issue duas vezes.
static CREATING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Fora do GitHub, o hub não cria a sub-issue (#444).
const NOT_GITHUB: &str = "o hub só cria sub-issues no GitHub: crie-a no rastreador e ligue-a ao \
                          épico (ela aparece como sub-issue fora do plano, para incluir) e ignore \
                          esta proposta";

/// O que a criação de uma proposta deu no rastreador.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Created {
    /// Criada e ligada ao épico como #n.
    Linked(i64),
    /// Criada como #n, mas a ligação ao épico falhou (o motivo): a issue
    /// existe e entra no plano do mesmo jeito.
    Unlinked(i64, String),
}

/// Cria as propostas ainda sem issue da versão em vigor do plano com o
/// GitHub do hub, fora do lock (#444).
async fn create_with_github(st: &HubState, run_id: i64) {
    let (hub, gh) = (st.hub.clone(), st.github.clone());
    let _ = tokio::task::spawn_blocking(move || {
        let client = {
            let h = hub.lock();
            h.epic_run(run_id)
                .ok()
                .flatten()
                .and_then(|r| h.find_project(&r.owner, &r.repo).ok().flatten())
                .and_then(|p| gh.as_ref().map(|g| g.client_for(&p)))
        };
        create_proposals(&hub, run_id, |run, p| match &client {
            Some(c) => create_github_sub_issue(c, run, p),
            None => Err("o hub não tem o GitHub configurado".into()),
        })
    })
    .await;
}

/// Cria, com `create`, as propostas ainda sem issue da versão em vigor do
/// plano (#444) e grava o resultado de cada uma
/// ([`Hub::resolve_epic_proposal`]): criada, o número provisório vira o da
/// issue no plano e a sub-issue ganha o nó; falhou, o erro fica na proposta.
/// Um evento por proposta (`proposal_created`, `proposal_failed`) e, se
/// alguma ficou sem issue, o pedido `proposta_falhou` com todas. Fora do
/// GitHub, nenhuma é criada. Devolve quantas ficaram sem issue.
pub(crate) fn create_proposals(
    hub: &ct_hub_store::SharedHub,
    run_id: i64,
    create: impl Fn(&EpicRun, &EpicProposal) -> Result<Created, String>,
) -> usize {
    let _one = CREATING.lock().unwrap_or_else(|e| e.into_inner());
    let (run, plan, github) = {
        let h = hub.lock();
        let Ok(Some(run)) = h.epic_run(run_id) else {
            return 0;
        };
        let Some(Ok(Some(plan))) = run.plan_version.map(|v| h.epic_plan(run_id, v)) else {
            return 0;
        };
        let github = h
            .find_project(&run.owner, &run.repo)
            .ok()
            .flatten()
            .is_some_and(|p| p.tracker.kind() == ct_core::TrackerKind::Github);
        (run, plan, github)
    };
    if run.status.is_terminal() || !plan.proposals.iter().any(EpicProposal::is_pending) {
        return 0;
    }
    for (i, p) in plan.proposals.iter().enumerate() {
        if !p.is_pending() {
            continue;
        }
        // Uma tentativa anterior que criou a issue e não gravou (o hub caiu
        // no meio): a sub-issue já está no espelho, e criar de novo a
        // duplicaria.
        let orphan = if github {
            hub.lock()
                .epic_proposal_orphan(run.id, plan.version, i)
                .ok()
                .flatten()
        } else {
            None
        };
        let r = match orphan {
            Some(n) => Ok(Created::Linked(n)),
            None if github => create(&run, p),
            None => Err(NOT_GITHUB.into()),
        };
        let (result, kind, number, message) = match r {
            Ok(Created::Linked(n)) if orphan.is_some() => (
                Ok(n),
                "proposal_created",
                Some(n),
                format!(
                    "proposta \"{}\" já existia como #{n} (sub-issue do épico, de uma \
                     tentativa anterior) e foi incluída no plano",
                    p.title
                ),
            ),
            Ok(Created::Linked(n)) => (
                Ok(n),
                "proposal_created",
                Some(n),
                format!(
                    "proposta \"{}\" criada como #{n} (sub-issue do épico) e incluída no plano",
                    p.title
                ),
            ),
            Ok(Created::Unlinked(n, why)) => (
                Ok(n),
                "proposal_created",
                Some(n),
                format!(
                    "proposta \"{}\" criada como #{n} e incluída no plano, mas não foi ligada \
                     ao épico ({why}): ligue-a à mão",
                    p.title
                ),
            ),
            Err(e) => (
                Err(e.clone()),
                "proposal_failed",
                None,
                format!("a criação da proposta \"{}\" falhou: {e}", p.title),
            ),
        };
        let h = hub.lock();
        let now = ct_core::now_ms();
        match h.resolve_epic_proposal(run.id, plan.version, i, result, now) {
            Ok(_) => event(&h, &run, kind, number, message),
            Err(e) => event(
                &h,
                &run,
                "proposal_failed",
                number,
                format!("{message}; o resultado não foi gravado no plano: {e}"),
            ),
        }
    }
    let h = hub.lock();
    let Ok(Some(plan)) = h.epic_plan(run.id, plan.version) else {
        return 0;
    };
    let failed: Vec<&EpicProposal> = plan.proposals.iter().filter(|p| p.is_pending()).collect();
    if failed.is_empty() {
        return 0;
    }
    let epic = format!("{}/{}#{}", run.owner, run.repo, run.epic);
    let text = super::plan::proposal_failure_text(&epic, &failed);
    let pending = |h: &Hub| {
        h.epic_decisions(run.id, true)
            .map(|v| {
                v.iter()
                    .any(|d| d.origin == EpicDecisionOrigin::PropostaFalhou)
            })
            .unwrap_or(false)
    };
    if !pending(&h) {
        if let Ok(d) = h.add_epic_decision(
            run.id,
            None,
            EpicDecisionOrigin::PropostaFalhou,
            &text,
            ct_core::now_ms(),
        ) {
            let _ = h.add_epic_run_event(&EpicRunEvent {
                run_id: run.id,
                at: ct_core::now_ms(),
                kind: "decision_requested".into(),
                reason: Some(EpicDecisionOrigin::PropostaFalhou.as_str().into()),
                message: format!("pedido {}: {text}", d.id),
                ..Default::default()
            });
        }
    }
    failed.len()
}

/// Cria a issue no GitHub e a liga como sub-issue do épico. A ligação que
/// falha não desfaz a criação: a issue entra no plano ([`Created::Unlinked`]).
fn create_github_sub_issue(
    gh: &ct_gh::GhClient,
    run: &EpicRun,
    p: &EpicProposal,
) -> Result<Created, String> {
    let mut body = p.body.trim().to_string();
    if !body.is_empty() {
        body.push_str("\n\n");
    }
    body.push_str(&format!("Parte do épico #{}.", run.epic));
    if let Some(f) = p.from {
        body.push_str(&format!(" Divide a #{f}."));
    }
    let v = gh
        .post_json(
            &format!("/repos/{}/{}/issues", run.owner, run.repo),
            &json!({ "title": p.title, "body": body }),
        )
        .map_err(|e| e.to_string())?;
    let number = v
        .get("number")
        .and_then(Value::as_i64)
        .ok_or("resposta do GitHub sem number")?;
    let Some(id) = v.get("id").and_then(Value::as_i64) else {
        return Ok(Created::Unlinked(
            number,
            "resposta do GitHub sem id".into(),
        ));
    };
    Ok(
        match gh.post_json(
            &format!(
                "/repos/{}/{}/issues/{}/sub_issues",
                run.owner, run.repo, run.epic
            ),
            &json!({ "sub_issue_id": id }),
        ) {
            Ok(_) => Created::Linked(number),
            Err(e) => Created::Unlinked(number, e.to_string()),
        },
    )
}

/// Fecha a issue `n` no GitHub como não planejada (#444, "fechar" a
/// sub-issue fora do plano).
fn close_github_issue(gh: &ct_gh::GhClient, owner: &str, repo: &str, n: i64) -> Result<(), String> {
    gh.patch_json(
        &format!("/repos/{owner}/{repo}/issues/{n}"),
        &json!({ "state": "closed", "state_reason": "not_planned" }),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// "Fechar" o pedido `issue_fora_do_plano` (#444): o hub fecha a sub-issue
/// no GitHub antes de gravar a resposta. Falhou, ou o projeto não é do
/// GitHub, o pedido segue pendente e a mensagem diz o que fazer.
async fn close_outside_issue(st: &HubState, decision_id: i64) -> Result<(), (i64, String)> {
    let (project, n) = {
        let h = st.hub.lock();
        let Some(d) = h.epic_decision(decision_id).map_err(ledger)? else {
            return Ok(());
        };
        let (Some(n), true, None) = (
            d.number,
            d.origin == EpicDecisionOrigin::IssueForaDoPlano,
            d.answer.as_ref(),
        ) else {
            return Ok(());
        };
        let run = h
            .epic_run(d.run_id)
            .map_err(ledger)?
            .ok_or_else(|| invalid("execução do pedido não encontrada"))?;
        let project = h
            .find_project(&run.owner, &run.repo)
            .map_err(ledger)?
            .ok_or_else(|| invalid("projeto da execução não está no hub"))?;
        (project, n)
    };
    let item = project.item_ref(n);
    if project.tracker.kind() != ct_core::TrackerKind::Github {
        return Err(invalid(format!(
            "o hub só fecha issues do GitHub: feche a {item} no rastreador (o pedido se resolve \
             quando o espelho a vir fechada) ou escolha ignorar"
        )));
    }
    let Some(gh) = st.github.clone() else {
        return Err(invalid(format!(
            "o hub não tem o GitHub configurado: feche a {item} à mão ou escolha ignorar"
        )));
    };
    tokio::task::spawn_blocking(move || {
        close_github_issue(
            &gh.client_for(&project),
            &project.gh_owner,
            &project.gh_repo,
            n,
        )
    })
    .await
    .map_err(|e| (-32603, e.to_string()))?
    .map_err(|e| invalid(format!("a {item} não foi fechada no GitHub: {e}")))
}

/// "Interromper agora": pausa e encerra já as sessões dirigidas pelo motor;
/// os nós estacionam e voltam com `session.resume` na retomada.
async fn interrupt(st: &HubState, p: &Value, now: i64) -> RpcResult {
    let (run, live) = {
        let h = st.hub.lock();
        let run = run_of(&h, p)?;
        let run = if run.status == EpicRunStatus::Pausado {
            run
        } else {
            h.set_epic_run_status(
                run.id,
                EpicRunStatus::Pausado,
                Some("interrompida"),
                None,
                now,
            )
            .map_err(ledger)?
        };
        let live = live_sessions(&h, &run).map_err(ledger)?;
        (run, live)
    };
    let port = HubPort(st.clone());
    let mut killed = 0;
    for (n, id) in live {
        if port
            .call(
                run.env_id.clone(),
                "session.kill",
                json!({ "session_id": id }),
            )
            .await
            .is_ok()
        {
            killed += 1;
            let h = st.hub.lock();
            h.set_epic_node_state(
                run.id,
                n,
                EpicNodeState::Estacionada,
                Some("interrompida"),
                now,
            )
            .map_err(ledger)?;
        }
    }
    {
        let h = st.hub.lock();
        event(
            &h,
            &run,
            "interrupted",
            None,
            format!("interrompida agora: {killed} sessão(ões) encerrada(s)"),
        );
    }
    st.epic_runs_changed();
    Ok(json!(run))
}

/// Cancela: o motor para de dirigir; a sessão de plano viva é encerrada.
/// As sessões das sub-issues ficam como estão (a limpeza é a de sempre).
async fn cancel(st: &HubState, p: &Value, now: i64) -> RpcResult {
    let run = {
        let h = st.hub.lock();
        let run = run_of(&h, p)?;
        let run = h
            .set_epic_run_status(run.id, EpicRunStatus::Cancelado, None, None, now)
            .map_err(ledger)?;
        event(&h, &run, "cancelled", None, "execução cancelada".into());
        run
    };
    if let Some(id) = &run.plan_session {
        let port = HubPort(st.clone());
        let _ = port
            .call(
                run.env_id.clone(),
                "session.kill",
                json!({ "session_id": id }),
            )
            .await;
        let h = st.hub.lock();
        let _ = h.set_epic_run_plan_session(run.id, None, now);
        event(
            &h,
            &run,
            "plan_session_ended",
            None,
            "execução cancelada: a sessão de plano foi encerrada".into(),
        );
    }
    st.epic_runs_changed();
    Ok(json!(run))
}

/// Responde um pedido de decisão e aplica o efeito no nó (veja #300 para o
/// replanejamento).
async fn decide(st: &HubState, p: &Value, by: &str, now: i64) -> RpcResult {
    let id = i64_param(p, "decision_id")?;
    let answer = str_param(p, "answer")?.to_string();
    // "aguardar" (#300): a sub-issue espera este bloqueante.
    let blocker = match p.get("blocker") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("blocker deve ser o número de uma issue"))?,
        ),
    };
    if answer == "fechar" {
        close_outside_issue(st, id).await?;
    }
    let (run, d, kill) = {
        let h = st.hub.lock();
        if let Some(b) = blocker {
            let pending = h.epic_decision(id).map_err(ledger)?;
            if answer != "aguardar" || pending.as_ref().and_then(|d| d.number) == Some(b) {
                return Err(invalid(
                    "blocker só com a resposta aguardar, e diferente da própria sub-issue",
                ));
            }
        }
        let d = h
            .answer_epic_decision(id, &answer, by, now)
            .map_err(ledger)?;
        let run = h
            .epic_run(d.run_id)
            .map_err(ledger)?
            .ok_or_else(|| invalid("execução do pedido não encontrada"))?;
        let kill = apply_answer(&h, &run, &d, blocker, now).map_err(ledger)?;
        let detail = match blocker {
            Some(b) => format!(" (esperando a #{b})"),
            None => String::new(),
        };
        // O motivo do pedido vai junto: a sessão de plano o recebe no
        // replanejamento.
        event(
            &h,
            &run,
            "decided",
            d.number,
            format!(
                "pedido {} ({}) respondido: {answer}{detail}. Motivo: {}",
                d.id, d.origin, d.text
            ),
        );
        (run, d, kill)
    };
    if let Some(sid) = kill {
        let _ = HubPort(st.clone())
            .call(
                run.env_id.clone(),
                "session.kill",
                json!({ "session_id": sid }),
            )
            .await;
    }
    // A proposta que falhou: outra tentativa agora (#444).
    if d.origin == EpicDecisionOrigin::PropostaFalhou && answer == "tentar_de_novo" {
        create_with_github(st, run.id).await;
    }
    st.epic_runs_changed();
    st.epic_runs.kick();
    Ok(json!(d))
}

/// O efeito da resposta no nó; devolve a sessão a encerrar (reiniciar).
pub(crate) fn apply_answer(
    h: &Hub,
    run: &EpicRun,
    d: &EpicDecision,
    blocker: Option<i64>,
    now: i64,
) -> ct_ledger::Result<Option<String>> {
    let answer = d.answer.as_deref().unwrap_or_default();
    // "incluir" a sub-issue fora do plano (#444) é replanejar: a sessão de
    // plano recebe o motivo e inclui a sub-issue no plano novo.
    if answer == "replanejar"
        || (d.origin == EpicDecisionOrigin::IssueForaDoPlano && answer == "incluir")
    {
        if run.status.can_transition(EpicRunStatus::Replanejando) {
            h.set_epic_run_status(run.id, EpicRunStatus::Replanejando, None, None, now)?;
        }
        return Ok(None);
    }
    // Propostas e sub-issues fora do plano (#444): "ignorar" a proposta tira
    // as pendentes do plano; "tentar_de_novo" cria de novo (quem chama);
    // "ignorar" e "fechar" a sub-issue fora do plano valem pela resposta.
    match d.origin {
        EpicDecisionOrigin::PropostaFalhou => {
            if answer == "ignorar" {
                let titles = h.ignore_pending_epic_proposals(run.id)?;
                if !titles.is_empty() {
                    event(
                        h,
                        run,
                        "proposal_ignored",
                        None,
                        format!(
                            "o plano segue sem a(s) proposta(s): {}",
                            titles
                                .iter()
                                .map(|t| format!("\"{t}\""))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    );
                }
            }
            return Ok(None);
        }
        EpicDecisionOrigin::IssueForaDoPlano => return Ok(None),
        _ => {}
    }
    // Sessão de plano ou de integração parada (#400): assumir deixa a sessão
    // como está (o desenvolvedor responde no terminal); reiniciar a encerra,
    // e o motor inicia outra no próximo ciclo.
    if d.number.is_none() && d.origin == EpicDecisionOrigin::SemProgresso {
        if answer != "reiniciar" {
            return Ok(None);
        }
        return match run.status {
            EpicRunStatus::Planejando | EpicRunStatus::Replanejando => {
                h.set_epic_run_plan_session(run.id, None, now)?;
                Ok(run.plan_session.clone())
            }
            EpicRunStatus::Integrando | EpicRunStatus::AguardandoMerge => {
                h.set_epic_run_integration_session(run.id, None, now)?;
                Ok(run.integration_session.clone())
            }
            _ => Ok(None),
        };
    }
    let Some(n) = d.number else {
        return Ok(None);
    };
    let Some(node) = h.epic_node(run.id, n)? else {
        return Ok(None);
    };
    let blocked = node.state == EpicNodeState::Bloqueada;
    match answer {
        "assumir" if node.state.can_transition(EpicNodeState::Assumida) => {
            h.set_epic_node_state(run.id, n, EpicNodeState::Assumida, None, now)?;
        }
        "mais_tentativas" if blocked => {
            // Zera as tentativas do fechamento e volta a acompanhar o PR.
            if let Some(w) = h.find_work_item(&run.owner, &run.repo, n)? {
                h.clear_autopilot_close(w.id)?;
            }
            let to = if node.pr.is_some() {
                EpicNodeState::EmPr
            } else {
                EpicNodeState::EmExecucao
            };
            h.set_epic_node_state(run.id, n, to, None, now)?;
            h.update_epic_node(
                run.id,
                n,
                &EpicNodePatch {
                    attempts: Some(0),
                    ..Default::default()
                },
                now,
            )?;
        }
        "reiniciar" if blocked => {
            h.set_epic_node_state(run.id, n, EpicNodeState::Pronta, None, now)?;
            h.update_epic_node(
                run.id,
                n,
                &EpicNodePatch {
                    session_id: Some(None),
                    attempts: Some(0),
                    ..Default::default()
                },
                now,
            )?;
            return Ok(node.session_id);
        }
        "manter" => {
            if let Some(p) = h.find_project(&run.owner, &run.repo)? {
                if let Some(i) = h.list_issues(p.id)?.into_iter().find(|i| i.gh_number == n) {
                    let prio = h
                        .find_work_item(&run.owner, &run.repo, n)?
                        .and_then(|w| w.priority);
                    if let Some(fp) = ct_hub_store::epic_issue_fingerprint(
                        &i.title,
                        i.body_hash.as_deref(),
                        prio.map(|p| p.as_str()),
                        &i.labels,
                    ) {
                        h.set_epic_plan_fingerprint(run.id, n, &fp)?;
                    }
                }
            }
        }
        // Com o bloqueante, a sub-issue espera por ele (aresta manual na
        // versão em vigor) e a sessão sai: volta nova quando ficar pronta.
        // Sem, fica bloqueada até outra decisão.
        "aguardar" => {
            if let Some(b) = blocker {
                h.add_epic_plan_blocker(run.id, n, b, "aguardar: decisão do desenvolvedor", now)?;
                if blocked {
                    h.set_epic_node_state(run.id, n, EpicNodeState::Pendente, None, now)?;
                    h.update_epic_node(
                        run.id,
                        n,
                        &EpicNodePatch {
                            session_id: Some(None),
                            ..Default::default()
                        },
                        now,
                    )?;
                    return Ok(node.session_id);
                }
            }
        }
        _ => {}
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_hub_store::{EpicPlanDraft, EpicPlanNodeInput, NewHubProject, SharedHub};
    use ct_ledger::{GithubSnapshot, IssueRow};

    fn state(branch: bool) -> HubState {
        let st = HubState::new(
            SharedHub::new(Hub::open_in_memory().unwrap()),
            "ui",
            "hub",
            "hub-id",
        );
        {
            let h = st.hub.lock();
            let pid = h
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
            let issue = |n: i64, parent: Option<i64>| IssueRow {
                gh_number: n,
                title: format!("ACME-{n}"),
                state: "open".into(),
                url: String::new(),
                updated_at: 1,
                parent_number: parent,
                body_hash: Some(format!("corpo-{n}")),
                ..Default::default()
            };
            h.apply_github(
                &GithubSnapshot {
                    project_id: pid,
                    issues: vec![issue(10, None), issue(11, Some(10))],
                    ..Default::default()
                },
                "env-a",
            )
            .unwrap();
            let branch = if branch { "'wip/10-x'" } else { "NULL" };
            h.conn()
                .execute_batch(&format!(
                    "INSERT INTO env (env_id, name, created_at, last_seen_at) VALUES ('env-a', 'a', 1, 1);
                     INSERT INTO work_item (project_id, gh_number, kind, status, branch, created_at)
                       VALUES ({pid}, 10, 'epic', 'em_execucao', {branch}, 1);"
                ))
                .unwrap();
            // O ambiente do disparo (#400): atribuído, em dia e online. O
            // handshake grava o protocolo de sync, não o RPC (#416).
            h.set_env_version("env-a", Some(SYNC), Some("9.9.9"))
                .unwrap();
            h.add_assignment("acme", "acme-web", "env-a", None).unwrap();
        }
        st.channels
            .open_for_test_with_protocol("env-a", Some("2.99"));
        st
    }

    /// O protocolo de sync que o handshake real grava em `HubEnv.protocol`.
    const SYNC: &str = ct_http::sync::SYNC_PROTOCOL_VERSION;

    async fn rpc(st: &HubState, m: &str, p: Value) -> RpcResult {
        call(st, m, p, false).await
    }

    #[tokio::test]
    async fn start_recusa_ambiente_sem_o_projeto_offline_ou_desatualizado() {
        let st = state(true);
        let start =
            |env: &str| json!({ "owner": "acme", "repo": "acme-web", "epic": 10, "env_id": env });
        let runs = |st: &HubState| st.hub.lock().active_epic_runs().unwrap().len();
        {
            let h = st.hub.lock();
            for e in [
                "env-sem",
                "env-off",
                "env-velho",
                "env-mudo",
                "env-mudo-rpc",
            ] {
                h.ingest(e, e, &[]).unwrap();
                // Todos gravam o protocolo de sync, como o handshake real:
                // a recusa por versão vem do `env.info`.
                h.set_env_version(e, Some(SYNC), Some("9.9.9")).unwrap();
            }
            // Online e em dia, mas sem o projeto atribuído.
            // Atribuído e em dia, mas sem canal aberto.
            h.add_assignment("acme", "acme-web", "env-off", None)
                .unwrap();
            // Atribuído e online, mas com RPC anterior ao protocolo do plano.
            h.add_assignment("acme", "acme-web", "env-velho", None)
                .unwrap();
            // Atribuído e online, mas o `env.info` não informa o protocolo.
            h.add_assignment("acme", "acme-web", "env-mudo", None)
                .unwrap();
            // Atribuído, com o canal aberto, mas que não responde ao `env.info`.
            h.add_assignment("acme", "acme-web", "env-mudo-rpc", None)
                .unwrap();
        }
        st.channels
            .open_for_test_with_protocol("env-sem", Some("2.99"));
        st.channels
            .open_for_test_with_protocol("env-velho", Some("2.1"));
        st.channels.open_for_test_with_protocol("env-mudo", None);
        st.channels.open_for_test_with_info("env-mudo-rpc", None);
        for (env, texto) in [
            ("env-sem", "não está atribuído"),
            ("env-off", "offline"),
            ("env-velho", "desatualizado"),
            ("env-mudo", "desatualizado"),
            ("env-mudo-rpc", "não informou a versão pelo env.info"),
        ] {
            let e = rpc(&st, "hub.epic_run.start", start(env))
                .await
                .unwrap_err();
            assert!(e.1.contains(texto), "{env}: {}", e.1);
            // Recusado antes de criar a execução.
            assert_eq!(runs(&st), 0, "{env}");
        }
        // Atribuição removida: recusa também o ambiente que servia.
        st.hub
            .lock()
            .remove_assignment("acme", "acme-web", "env-a")
            .unwrap();
        let e = rpc(&st, "hub.epic_run.start", start("env-a"))
            .await
            .unwrap_err();
        assert!(e.1.contains("não está atribuído"), "{}", e.1);
        assert_eq!(runs(&st), 0);
        st.hub
            .lock()
            .add_assignment("acme", "acme-web", "env-a", None)
            .unwrap();
        assert!(rpc(&st, "hub.epic_run.start", start("env-a")).await.is_ok());
        assert_eq!(runs(&st), 1);
    }

    #[tokio::test]
    async fn dispara_aprova_pausa_retoma_e_cancela_com_eventos() {
        let st = state(true);
        let start = json!({ "owner": "acme", "repo": "acme-web", "epic": 10, "env_id": "env-a" });
        // Ambiente desconhecido e épico sem sub-issues: recusados.
        let mut bad = start.clone();
        bad["env_id"] = json!("env-x");
        assert!(rpc(&st, "hub.epic_run.start", bad).await.is_err());
        let mut bad = start.clone();
        bad["epic"] = json!(11);
        assert!(rpc(&st, "hub.epic_run.start", bad).await.is_err());
        let run = rpc(&st, "hub.epic_run.start", start.clone()).await.unwrap();
        let id = run["id"].as_i64().unwrap();
        assert_eq!(run["status"], "planejando");
        // Uma ativa por épico.
        assert!(rpc(&st, "hub.epic_run.start", start).await.is_err());
        st.hub
            .lock()
            .save_epic_plan_draft(
                id,
                &EpicPlanDraft {
                    nodes: vec![EpicPlanNodeInput {
                        number: 11,
                        model: Some("haiku".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        let r = rpc(
            &st,
            "hub.epic_run.approve",
            json!({ "run_id": id, "version": 1, "max_parallel": 3, "code_review": true }),
        )
        .await
        .unwrap();
        assert_eq!(
            (r["status"].as_str(), r["max_parallel"].as_i64()),
            (Some("executando"), Some(3))
        );
        let v = rpc(&st, "hub.epic_run.status", json!({ "run_id": id }))
            .await
            .unwrap();
        // Impressão do formato novo (#397): prefixo `e2:` + 16 hex.
        let fp = v["plan"]["nodes"][0]["fingerprint"].as_str().unwrap();
        assert!(fp.starts_with("e2:") && fp.len() == 19, "{fp}");
        assert_eq!(v["titles"]["11"], "ACME-11");
        let r = rpc(&st, "hub.epic_run.pause", json!({ "run_id": id }))
            .await
            .unwrap();
        assert_eq!(r["status"], "pausado");
        assert!(rpc(&st, "hub.epic_run.pause", json!({ "run_id": id }))
            .await
            .is_err());
        let r = rpc(&st, "hub.epic_run.resume", json!({ "run_id": id }))
            .await
            .unwrap();
        assert_eq!(r["status"], "executando");
        assert!(rpc(&st, "hub.epic_run.resume", json!({ "run_id": id }))
            .await
            .is_err());
        let r = rpc(
            &st,
            "hub.epic_run.set_parallel",
            json!({ "run_id": id, "max_parallel": 1 }),
        )
        .await
        .unwrap();
        assert_eq!(r["max_parallel"], 1);
        let r = rpc(&st, "hub.epic_run.cancel", json!({ "run_id": id }))
            .await
            .unwrap();
        assert_eq!(r["status"], "cancelado");
        let kinds: Vec<String> = st
            .hub
            .lock()
            .epic_run_events(id, 0, 50)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                "created",
                "plan_approved",
                "paused",
                "unpaused",
                "parallel_set",
                "cancelled"
            ]
        );
        assert!(rpc(&st, "hub.epic_run.list", Value::Null)
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
        // Com `ended_since`, a cancelada aparece no histórico (#341).
        let hist = rpc(&st, "hub.epic_run.list", json!({ "ended_since": 0 }))
            .await
            .unwrap();
        assert_eq!(hist.as_array().unwrap().len(), 1, "{hist}");
        assert_eq!(hist[0]["status"], "cancelado");
        let futuro = rpc(&st, "hub.epic_run.list", json!({ "ended_since": i64::MAX }))
            .await
            .unwrap();
        assert!(futuro.as_array().unwrap().is_empty());
    }

    /// #443: cancelar na aprovação do plano (e no replanejamento) encerra a
    /// sessão de plano e não aprova nada.
    #[tokio::test]
    async fn cancela_na_aprovacao_e_no_replanejamento() {
        for status in [
            EpicRunStatus::AguardandoAprovacao,
            EpicRunStatus::Replanejando,
        ] {
            let st = state(true);
            let run = rpc(
                &st,
                "hub.epic_run.start",
                json!({ "owner": "acme", "repo": "acme-web", "epic": 10, "env_id": "env-a" }),
            )
            .await
            .unwrap();
            let id = run["id"].as_i64().unwrap();
            {
                let h = st.hub.lock();
                h.save_epic_plan_draft(
                    id,
                    &EpicPlanDraft {
                        nodes: vec![EpicPlanNodeInput {
                            number: 11,
                            model: Some("haiku".into()),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    1,
                )
                .unwrap();
                // Gravar o plano já leva a `aguardando_aprovacao`.
                if status != EpicRunStatus::AguardandoAprovacao {
                    h.set_epic_run_status(id, status, None, None, 5).unwrap();
                }
                h.set_epic_run_plan_session(id, Some("s-plano"), 5).unwrap();
            }
            let r = rpc(&st, "hub.epic_run.cancel", json!({ "run_id": id }))
                .await
                .unwrap();
            assert_eq!(r["status"], "cancelado", "{status}");
            let run = st.hub.lock().epic_run(id).unwrap().unwrap();
            assert_eq!(run.plan_session, None, "{status}");
            let kinds: Vec<String> = st
                .hub
                .lock()
                .epic_run_events(id, 0, 50)
                .unwrap()
                .into_iter()
                .map(|e| e.kind)
                .collect();
            assert!(kinds.contains(&"cancelled".to_string()), "{kinds:?}");
            assert!(!kinds.contains(&"plan_approved".to_string()), "{kinds:?}");
            // #442: o encerramento da sessão de plano fica nos eventos.
            assert_eq!(
                kinds.last().map(String::as_str),
                Some("plan_session_ended"),
                "{kinds:?}"
            );
        }
    }

    /// #341: o `/code-review` da integração liga e desliga depois da
    /// aprovação, até a sessão de integração começar.
    #[tokio::test]
    async fn code_review_muda_ate_a_integracao_comecar() {
        let st = state(true);
        let run = rpc(
            &st,
            "hub.epic_run.start",
            json!({ "owner": "acme", "repo": "acme-web", "epic": 10, "env_id": "env-a" }),
        )
        .await
        .unwrap();
        let id = run["id"].as_i64().unwrap();
        assert_eq!(run["code_review"], false);
        let r = rpc(
            &st,
            "hub.epic_run.set_code_review",
            json!({ "run_id": id, "code_review": true }),
        )
        .await
        .unwrap();
        assert_eq!(r["code_review"], true);
        let ev = st.hub.lock().epic_run_events(id, 0, 50).unwrap();
        assert!(ev
            .iter()
            .any(|e| e.kind == "code_review_set" && e.message.contains("ligado")));
        // Sem o valor: recusa.
        assert!(
            rpc(&st, "hub.epic_run.set_code_review", json!({ "run_id": id }))
                .await
                .is_err()
        );
        // Com a integração já começada: recusa, com o motivo.
        st.hub
            .lock()
            .conn()
            .execute(
                "UPDATE epic_run SET integration_session = 's-int' WHERE id = ?1",
                [id],
            )
            .unwrap();
        let e = rpc(
            &st,
            "hub.epic_run.set_code_review",
            json!({ "run_id": id, "code_review": false }),
        )
        .await
        .unwrap_err();
        assert!(e.1.contains("integração já começou"), "{e:?}");
    }

    /// #341: a visão traz o PR do épico (`wip` → base), o aberto antes do
    /// fechado.
    #[tokio::test]
    async fn visao_traz_o_pr_do_epico() {
        let st = state(true);
        let run = rpc(
            &st,
            "hub.epic_run.start",
            json!({ "owner": "acme", "repo": "acme-web", "epic": 10, "env_id": "env-a" }),
        )
        .await
        .unwrap();
        let id = run["id"].as_i64().unwrap();
        let v = rpc(&st, "hub.epic_run.status", json!({ "run_id": id }))
            .await
            .unwrap();
        assert!(v["epic_pr"].is_null(), "{v}");
        {
            let h = st.hub.lock();
            let pid = h.find_project("acme", "acme-web").unwrap().unwrap().id;
            let wi = h
                .find_work_item("acme", "acme-web", 10)
                .unwrap()
                .unwrap()
                .id;
            h.conn()
                .execute_batch(&format!(
                    "INSERT INTO pr_cache (project_id, number, work_item_id, head, base, state, url,
                                           updated_at, synced_at)
                     VALUES ({pid}, 90, {wi}, 'wip/10-x', 'develop', 'closed', 'u90', 1, 1),
                            ({pid}, 91, {wi}, 'wip/10-x', 'develop', 'open', 'u91', 2, 2),
                            ({pid}, 92, {wi}, 'feat/10-y', 'develop', 'open', 'u92', 3, 3);"
                ))
                .unwrap();
        }
        let v = rpc(&st, "hub.epic_run.status", json!({ "run_id": id }))
            .await
            .unwrap();
        assert_eq!(v["epic_pr"]["number"], 91, "{v}");
        assert_eq!(v["epic_pr"]["url"], "u91");
    }

    /// #341: o épico sem `wip` dispara; o motor a cria antes do plano.
    #[tokio::test]
    async fn sem_wip_dispara() {
        let st = state(false);
        let run = rpc(
            &st,
            "hub.epic_run.start",
            json!({ "owner": "acme", "repo": "acme-web", "epic": 10, "env_id": "env-a" }),
        )
        .await
        .unwrap();
        assert_eq!(run["status"], "planejando");
    }

    #[tokio::test]
    async fn decisoes_assumir_mais_tentativas_e_manter() {
        let st = state(true);
        let run = rpc(
            &st,
            "hub.epic_run.start",
            json!({ "owner": "acme", "repo": "acme-web", "epic": 10, "env_id": "env-a" }),
        )
        .await
        .unwrap();
        let id = run["id"].as_i64().unwrap();
        {
            let h = st.hub.lock();
            h.save_epic_plan_draft(
                id,
                &EpicPlanDraft {
                    nodes: vec![EpicPlanNodeInput {
                        number: 11,
                        model: Some("haiku".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        }
        rpc(
            &st,
            "hub.epic_run.approve",
            json!({ "run_id": id, "version": 1 }),
        )
        .await
        .unwrap();
        let ask = |origin| {
            let h = st.hub.lock();
            for to in [
                EpicNodeState::Pronta,
                EpicNodeState::EmExecucao,
                EpicNodeState::Bloqueada,
            ] {
                let _ = h.set_epic_node_state(id, 11, to, None, 2);
            }
            h.add_epic_decision(id, Some(11), origin, "x", 2)
                .unwrap()
                .id
        };
        let d = ask(ct_core::EpicDecisionOrigin::CiEsgotado);
        assert!(rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d, "answer": "talvez" })
        )
        .await
        .is_err());
        rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d, "answer": "mais_tentativas" }),
        )
        .await
        .unwrap();
        assert_eq!(
            st.hub.lock().epic_node(id, 11).unwrap().unwrap().state,
            EpicNodeState::EmExecucao
        );
        let d = ask(ct_core::EpicDecisionOrigin::SemProgresso);
        rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d, "answer": "assumir" }),
        )
        .await
        .unwrap();
        assert_eq!(
            st.hub.lock().epic_node(id, 11).unwrap().unwrap().state,
            EpicNodeState::Assumida
        );
        // Pedido de merge já enviado (#341): a devolução o esquece, para o
        // motor pedir de novo; as tentativas ficam.
        let wi = {
            let h = st.hub.lock();
            h.set_work_item_branch_if_missing("acme", "acme-web", 11, "feat/11-x")
                .unwrap();
            let wi = h
                .find_work_item("acme", "acme-web", 11)
                .unwrap()
                .unwrap()
                .id;
            h.save_autopilot_close(
                &ct_hub_store::CloseState {
                    work_item_id: wi,
                    attempts: 2,
                    merge_head: Some("abc".into()),
                    last_sent_at: Some(5),
                    ..Default::default()
                },
                5,
            )
            .unwrap();
            wi
        };
        let n = rpc(
            &st,
            "hub.epic_run.handback",
            json!({ "run_id": id, "number": 11 }),
        )
        .await
        .unwrap();
        assert_eq!(n["state"], "em_execucao");
        let c = st
            .hub
            .lock()
            .autopilot_close_states()
            .unwrap()
            .into_iter()
            .find(|c| c.work_item_id == wi)
            .unwrap();
        assert_eq!((c.merge_head, c.attempts), (None, 2));
        // Replanejar leva a execução a replanejando.
        let d = st
            .hub
            .lock()
            .add_epic_decision(id, None, ct_core::EpicDecisionOrigin::IssueAlterada, "x", 3)
            .unwrap()
            .id;
        rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d, "answer": "replanejar" }),
        )
        .await
        .unwrap();
        assert_eq!(
            st.hub.lock().epic_run(id).unwrap().unwrap().status,
            EpicRunStatus::Replanejando
        );
    }

    #[tokio::test]
    async fn aguardar_com_bloqueante_espera_e_replanejar_vai_ao_plano() {
        let st = state(true);
        let run = rpc(
            &st,
            "hub.epic_run.start",
            json!({ "owner": "acme", "repo": "acme-web", "epic": 10, "env_id": "env-a" }),
        )
        .await
        .unwrap();
        let id = run["id"].as_i64().unwrap();
        st.hub
            .lock()
            .save_epic_plan_draft(
                id,
                &EpicPlanDraft {
                    nodes: vec![EpicPlanNodeInput {
                        number: 11,
                        model: Some("haiku".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                1,
            )
            .unwrap();
        rpc(
            &st,
            "hub.epic_run.approve",
            json!({ "run_id": id, "version": 1 }),
        )
        .await
        .unwrap();
        let d = {
            let h = st.hub.lock();
            for to in [
                EpicNodeState::Pronta,
                EpicNodeState::EmExecucao,
                EpicNodeState::Bloqueada,
            ] {
                h.set_epic_node_state(id, 11, to, None, 2).unwrap();
            }
            h.add_epic_decision(
                id,
                Some(11),
                ct_core::EpicDecisionOrigin::PlanoErrado,
                "falta a #20",
                2,
            )
            .unwrap()
            .id
        };
        // Bloqueante igual à sub-issue: recusado sem responder.
        assert!(rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d, "answer": "aguardar", "blocker": 11 })
        )
        .await
        .is_err());
        rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d, "answer": "aguardar", "blocker": 20 }),
        )
        .await
        .unwrap();
        {
            let h = st.hub.lock();
            let n = h.epic_node(id, 11).unwrap().unwrap();
            assert_eq!((n.state, n.session_id), (EpicNodeState::Pendente, None));
            let plan = h.epic_plan(id, 1).unwrap().unwrap();
            assert!(plan.edges.iter().any(|e| (e.number, e.blocker) == (11, 20)));
        }
        // Replanejar: a execução vai a replanejando, com o motivo nos eventos.
        let d = st
            .hub
            .lock()
            .add_epic_decision(
                id,
                Some(11),
                ct_core::EpicDecisionOrigin::PlanoErrado,
                "escopo errado",
                3,
            )
            .unwrap()
            .id;
        rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d, "answer": "replanejar" }),
        )
        .await
        .unwrap();
        let h = st.hub.lock();
        assert_eq!(
            h.epic_run(id).unwrap().unwrap().status,
            EpicRunStatus::Replanejando
        );
        let ev = h.epic_run_events_tail(id, 1).unwrap();
        assert!(
            ev[0].message.contains("Motivo: escopo errado"),
            "{:?}",
            ev[0]
        );
    }

    /// Execução do épico 10 com o rascunho v1: a 11, mais as propostas
    /// "Migração" (a 11 espera por ela) e "Docs" (depois da "Migração").
    fn run_with_proposals(st: &HubState) -> i64 {
        let h = st.hub.lock();
        let pid = h.find_project("acme", "acme-web").unwrap().unwrap().id;
        let r = h
            .create_epic_run(
                &NewEpicRun {
                    project_id: pid,
                    epic: 10,
                    env_id: "env-a".into(),
                    started_by: "fulano".into(),
                    max_parallel: None,
                    plan_model: None,
                    plan_effort: None,
                },
                1,
            )
            .unwrap();
        let prop = |t: &str, position: i64| EpicProposal {
            kind: "nova".into(),
            title: t.into(),
            model: Some("sonnet".into()),
            areas: vec![format!("docs/{t}/")],
            position: Some(position),
            reason: format!("faltou {t}"),
            ..Default::default()
        };
        let mut mig = prop("Migração", 0);
        mig.blocks = vec![11];
        let mut docs = prop("Docs", 1);
        docs.blocked_by = vec![ct_hub_store::EpicProposalBlocker {
            proposal: Some(0),
            reason: "usa a tabela".into(),
            ..Default::default()
        }];
        h.save_epic_plan_draft(
            r.id,
            &EpicPlanDraft {
                nodes: vec![EpicPlanNodeInput {
                    number: 11,
                    model: Some("haiku".into()),
                    ..Default::default()
                }],
                proposals: vec![mig, docs],
                ..Default::default()
            },
            1,
        )
        .unwrap();
        r.id
    }

    fn kinds(st: &HubState, id: i64) -> Vec<String> {
        st.hub
            .lock()
            .epic_run_events(id, 0, 100)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect()
    }

    fn pending(st: &HubState, id: i64) -> Vec<EpicDecision> {
        st.hub.lock().epic_decisions(id, true).unwrap()
    }

    /// #444: a tela de aprovação vê o plano com as propostas; a aprovação as
    /// põe no plano em vigor; a falha da criação vira um pedido só; a
    /// criação troca o provisório pelo número; "ignorar" segue sem a que
    /// falhou.
    #[tokio::test]
    async fn propostas_entram_no_plano_e_a_falha_vira_pedido() {
        let st = state(true);
        let id = run_with_proposals(&st);
        let v = rpc(&st, "hub.epic_run.status", json!({ "run_id": id }))
            .await
            .unwrap();
        let numbers = |p: &Value| -> Vec<i64> {
            p["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n["number"].as_i64().unwrap())
                .collect()
        };
        assert_eq!(numbers(&v["plan"]), vec![11]);
        assert_eq!(numbers(&v["preview"]), vec![-1, 11, -2]);
        assert_eq!(v["preview"]["edges"].as_array().unwrap().len(), 2);
        // O modelo da proposta muda na aprovação, pelo número provisório.
        rpc(
            &st,
            "hub.epic_run.set_node",
            json!({ "run_id": id, "number": -2, "model": "haiku", "effort": "low" }),
        )
        .await
        .unwrap();
        // Este hub não tem GitHub: a aprovação passa, a criação falha e
        // vira um pedido só, com as duas.
        let r = rpc(
            &st,
            "hub.epic_run.approve",
            json!({ "run_id": id, "version": 1 }),
        )
        .await
        .unwrap();
        assert_eq!(r["status"], "executando");
        let v = rpc(&st, "hub.epic_run.status", json!({ "run_id": id }))
            .await
            .unwrap();
        assert_eq!(numbers(&v["plan"]), vec![-1, 11, -2]);
        assert!(v["preview"].is_null());
        assert_eq!(v["plan"]["nodes"][2]["model"], "haiku");
        let d = pending(&st, id);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].origin, EpicDecisionOrigin::PropostaFalhou);
        assert_eq!(
            d[0].options,
            vec!["tentar_de_novo", "ignorar", "replanejar"]
        );
        assert!(
            d[0].text
                .contains("\"Migração\" (o hub não tem o GitHub configurado)"),
            "{}",
            d[0].text
        );
        let k = kinds(&st, id);
        assert_eq!(
            k.iter().filter(|k| *k == "proposal_failed").count(),
            2,
            "{k:?}"
        );
        assert_eq!(k.last().map(String::as_str), Some("decision_requested"));
        // Outra tentativa: a "Migração" é criada (a ligação ao épico falha,
        // mas a issue existe e entra); a "Docs" falha de novo, sem outro
        // pedido.
        let calls = std::sync::Mutex::new(Vec::new());
        let left = create_proposals(&st.hub, id, |_, p| {
            calls.lock().unwrap().push(p.title.clone());
            match p.title.as_str() {
                "Migração" => Ok(Created::Unlinked(40, "422".into())),
                _ => Err("403".into()),
            }
        });
        assert_eq!(left, 1);
        assert_eq!(*calls.lock().unwrap(), vec!["Migração", "Docs"]);
        assert_eq!(pending(&st, id).len(), 1);
        {
            let h = st.hub.lock();
            let plan = h.epic_plan(id, 1).unwrap().unwrap();
            assert_eq!(
                plan.nodes.iter().map(|n| n.number).collect::<Vec<_>>(),
                vec![40, 11, -2]
            );
            assert_eq!(
                plan.edges
                    .iter()
                    .map(|e| (e.number, e.blocker))
                    .collect::<Vec<_>>(),
                vec![(-2, 40), (11, 40)]
            );
            assert!(h.epic_node(id, 40).unwrap().is_some());
            let ev = h.epic_run_events(id, 0, 100).unwrap();
            let created = ev.iter().find(|e| e.kind == "proposal_created").unwrap();
            assert_eq!(created.number, Some(40));
            assert!(
                created.message.contains("não foi ligada ao épico (422)"),
                "{}",
                created.message
            );
        }
        // Só a pendente é tentada de novo.
        calls.lock().unwrap().clear();
        create_proposals(&st.hub, id, |_, p| {
            calls.lock().unwrap().push(p.title.clone());
            Err("403".into())
        });
        assert_eq!(*calls.lock().unwrap(), vec!["Docs"]);
        // Ignorar: a "Docs" sai do plano e o pedido fecha.
        let d = pending(&st, id).remove(0);
        rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d.id, "answer": "ignorar" }),
        )
        .await
        .unwrap();
        assert!(pending(&st, id).is_empty());
        let plan = st.hub.lock().epic_plan(id, 1).unwrap().unwrap();
        assert_eq!(
            plan.nodes.iter().map(|n| n.number).collect::<Vec<_>>(),
            vec![40, 11]
        );
        assert!(plan.proposals[1].ignored);
        assert!(kinds(&st, id).contains(&"proposal_ignored".to_string()));
        // Nada pendente: não cria nada.
        assert_eq!(create_proposals(&st.hub, id, |_, _| panic!("não chama")), 0);
    }

    /// #444: a issue que uma tentativa anterior criou sem gravar (o hub caiu
    /// no meio) é adotada pelo espelho, sem criar outra.
    #[tokio::test]
    async fn criacao_interrompida_adota_a_issue_do_espelho() {
        use ct_ledger::{GithubSnapshot, IssueRow};
        let st = state(true);
        let id = run_with_proposals(&st);
        rpc(
            &st,
            "hub.epic_run.approve",
            json!({ "run_id": id, "version": 1 }),
        )
        .await
        .unwrap();
        {
            let h = st.hub.lock();
            let pid = h.find_project("acme", "acme-web").unwrap().unwrap().id;
            h.apply_github(
                &GithubSnapshot {
                    project_id: pid,
                    issues: vec![IssueRow {
                        gh_number: 41,
                        title: "Migração".into(),
                        state: "open".into(),
                        url: String::new(),
                        updated_at: ct_core::now_ms() + 60_000,
                        parent_number: Some(10),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                "env-a",
            )
            .unwrap();
        }
        let calls = std::sync::Mutex::new(Vec::new());
        let left = create_proposals(&st.hub, id, |_, p| {
            calls.lock().unwrap().push(p.title.clone());
            Ok(Created::Linked(42))
        });
        assert_eq!(left, 0);
        assert_eq!(*calls.lock().unwrap(), vec!["Docs"]);
        let plan = st.hub.lock().epic_plan(id, 1).unwrap().unwrap();
        assert_eq!(
            plan.proposals.iter().map(|p| p.issue).collect::<Vec<_>>(),
            vec![Some(41), Some(42)]
        );
    }

    /// #444: sub-issue fora do plano: "incluir" replaneja, "ignorar" vale
    /// para a execução, "fechar" sem GitHub é recusado e o pedido segue.
    #[tokio::test]
    async fn sub_issue_fora_do_plano_incluir_ignorar_e_fechar() {
        let st = state(true);
        let id = {
            let h = st.hub.lock();
            let pid = h.find_project("acme", "acme-web").unwrap().unwrap().id;
            let issue = |n: i64| IssueRow {
                gh_number: n,
                title: format!("ACME-{n}"),
                state: "open".into(),
                url: String::new(),
                updated_at: 2,
                parent_number: (n != 10).then_some(10),
                ..Default::default()
            };
            h.apply_github(
                &GithubSnapshot {
                    project_id: pid,
                    issues: vec![issue(10), issue(11), issue(12), issue(13)],
                    ..Default::default()
                },
                "env-a",
            )
            .unwrap();
            let r = h
                .create_epic_run(
                    &NewEpicRun {
                        project_id: pid,
                        epic: 10,
                        env_id: "env-a".into(),
                        started_by: "fulano".into(),
                        max_parallel: None,
                        plan_model: None,
                        plan_effort: None,
                    },
                    1,
                )
                .unwrap();
            h.save_epic_plan_draft(
                r.id,
                &EpicPlanDraft {
                    nodes: vec![EpicPlanNodeInput {
                        number: 11,
                        model: Some("haiku".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                1,
            )
            .unwrap();
            r.id
        };
        rpc(
            &st,
            "hub.epic_run.approve",
            json!({ "run_id": id, "version": 1 }),
        )
        .await
        .unwrap();
        assert_eq!(
            st.hub.lock().epic_outside_plan(id).unwrap(),
            [12, 13].into()
        );
        let ask = |n: i64| {
            st.hub
                .lock()
                .add_epic_decision(id, Some(n), EpicDecisionOrigin::IssueForaDoPlano, "fora", 2)
                .unwrap()
                .id
        };
        let (d12, d13) = (ask(12), ask(13));
        // Fechar sem GitHub: recusado, o pedido segue pendente.
        let e = rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d13, "answer": "fechar" }),
        )
        .await
        .unwrap_err();
        assert!(e.1.contains("não tem o GitHub configurado"), "{}", e.1);
        assert_eq!(pending(&st, id).len(), 2);
        rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d13, "answer": "ignorar" }),
        )
        .await
        .unwrap();
        assert_eq!(st.hub.lock().epic_outside_plan(id).unwrap(), [12].into());
        // Tudo mesclado com a 12 fora do plano: retomar volta a executar.
        rpc(&st, "hub.epic_run.pause", json!({ "run_id": id }))
            .await
            .unwrap();
        st.hub
            .lock()
            .set_epic_node_state(id, 11, EpicNodeState::Mesclada, None, 3)
            .unwrap();
        let r = rpc(&st, "hub.epic_run.resume", json!({ "run_id": id }))
            .await
            .unwrap();
        assert_eq!(r["status"], "executando");
        // Incluir: replanejar, com o motivo no evento para a sessão de plano.
        rpc(
            &st,
            "hub.epic_run.decide",
            json!({ "decision_id": d12, "answer": "incluir" }),
        )
        .await
        .unwrap();
        let run = st.hub.lock().epic_run(id).unwrap().unwrap();
        assert_eq!(run.status, EpicRunStatus::Replanejando);
        let ev = st.hub.lock().epic_run_events(id, 0, 100).unwrap();
        assert!(ev
            .iter()
            .any(|e| e.kind == "decided" && e.message.contains("respondido: incluir")));
    }

    /// #444: a proposta vira issue e sub-issue do épico no GitHub; a ligação
    /// que falha não desfaz a issue; "fechar" fecha como não planejada.
    #[tokio::test]
    async fn github_cria_a_proposta_e_fecha_a_sub_issue() {
        use ct_gh::fake::{fake_gh, FakeGitHub};
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = ct_gh::GhClient::new(
            ct_gh::GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let run = {
            let st = state(true);
            let id = run_with_proposals(&st);
            let run = st.hub.lock().epic_run(id).unwrap().unwrap();
            run
        };
        let mut p = EpicProposal {
            kind: "dividir".into(),
            title: "Parte A".into(),
            body: "o começo".into(),
            from: Some(11),
            ..Default::default()
        };
        gh.set(
            "/repos/acme/acme-web/issues",
            json!({ "number": 40, "id": 9040 }),
        );
        gh.set("/repos/acme/acme-web/issues/10/sub_issues", json!({}));
        assert_eq!(
            create_github_sub_issue(&client, &run, &p),
            Ok(Created::Linked(40))
        );
        let posted = gh.posted();
        assert_eq!(posted[0].1["title"], "Parte A");
        assert_eq!(
            posted[0].1["body"],
            "o começo\n\nParte do épico #10. Divide a #11."
        );
        assert_eq!(posted[1].1["sub_issue_id"], 9040);
        gh.fail_next("/repos/acme/acme-web/issues/10/sub_issues", 422, &[]);
        assert!(matches!(
            create_github_sub_issue(&client, &run, &p),
            Ok(Created::Unlinked(40, _))
        ));
        p.title = "Parte B".into();
        gh.fail_next("/repos/acme/acme-web/issues", 403, &[]);
        assert!(create_github_sub_issue(&client, &run, &p).is_err());
        gh.set("/repos/acme/acme-web/issues/12", json!({ "number": 12 }));
        close_github_issue(&client, "acme", "acme-web", 12).unwrap();
        let last = gh.posted().pop().unwrap();
        assert_eq!(last.0, "/repos/acme/acme-web/issues/12");
        assert_eq!(
            last.1,
            json!({ "state": "closed", "state_reason": "not_planned" })
        );
    }
}
