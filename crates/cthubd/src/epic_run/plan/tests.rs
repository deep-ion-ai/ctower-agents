use super::*;
use crate::autopilot::plan::{FEEDBACK_CI, MERGE_GREEN};
use ct_core::{EpicPlanState, PrState};
use ct_hub_store::{EpicPlanEdge, EpicPlanNode};
use ct_ledger::{CheckSource, PrCheck, PrChecks, PrFeedback, PrRow};

const T: i64 = 1_000_000_000;
const WIP: &str = "wip/10-epico";

fn run(status: EpicRunStatus) -> EpicRun {
    EpicRun {
        id: 1,
        project_id: 1,
        owner: "acme".into(),
        repo: "acme-web".into(),
        epic: 10,
        env_id: "env-a".into(),
        status,
        plan_version: Some(1),
        max_parallel: 2,
        code_review: false,
        started_by: "fulano".into(),
        plan_session: None,
        plan_model: None,
        plan_effort: None,
        integration_session: None,
        integration_pr_floor: None,
        paused_reason: None,
        resume_at: None,
        created_at: 0,
        updated_at: 0,
        ended_at: None,
    }
}

fn pnode(n: i64, areas: &[&str]) -> EpicPlanNode {
    EpicPlanNode {
        number: n,
        position: n,
        model: Some("sonnet".into()),
        effort: Some("medium".into()),
        areas: areas.iter().map(|a| a.to_string()).collect(),
        reason: String::new(),
        fingerprint: Some(format!("e2:f{n}")),
    }
}

fn edge(n: i64, b: i64) -> EpicPlanEdge {
    EpicPlanEdge {
        number: n,
        blocker: b,
        reason: String::new(),
        source: "analysis".into(),
    }
}

fn node(n: i64, state: EpicNodeState) -> EpicNode {
    EpicNode {
        run_id: 1,
        number: n,
        state,
        prev_state: None,
        session_id: None,
        worktree: None,
        pr: None,
        attempts: 0,
        assumed_since: None,
        reason: None,
        rebase_head: None,
        rebase_at: None,
        updated_at: T - 60_000,
    }
}

/// Execução em `status` com o plano `nodes` (todos pendentes, com título e
/// a impressão digital do plano) e as arestas.
fn snap(status: EpicRunStatus, plan: Vec<EpicPlanNode>, edges: Vec<EpicPlanEdge>) -> Snapshot {
    let items = plan
        .iter()
        .map(|n| {
            (
                n.number,
                ItemSnap {
                    title: Some(format!("Sub-issue {}", n.number)),
                    fingerprint: n.fingerprint.clone(),
                    ..Default::default()
                },
            )
        })
        .collect();
    let nodes = plan
        .iter()
        .map(|n| node(n.number, EpicNodeState::Pendente))
        .collect();
    Snapshot {
        now: T,
        run: run(status),
        plan: Some(EpicPlan {
            run_id: 1,
            version: 1,
            state: EpicPlanState::Aprovado,
            summary: String::new(),
            nodes: plan,
            edges,
            proposals: vec![],
            session_id: None,
            created_at: 0,
            approved_at: Some(0),
            approved_by: None,
        }),
        nodes,
        wip: WIP.into(),
        items,
        external: BTreeMap::new(),
        sessions: BTreeMap::new(),
        env_online: true,
        exhausted: None,
        pending: HashSet::new(),
        max_ci_attempts: 2,
        idle_timeout_min: 30,
        handback_at: BTreeMap::new(),
        integration: IntegrationSnap::default(),
        revivals: BTreeMap::new(),
        stall_floor: 0,
        outside: BTreeSet::new(),
        proposal_floor: 0,
        external_waiting: BTreeSet::new(),
    }
}

fn set(s: &mut Snapshot, n: i64, f: impl FnOnce(&mut EpicNode)) {
    f(s.nodes.iter_mut().find(|x| x.number == n).unwrap());
}

/// Nó `n` em `state` com a sessão `s-n` no estado dado (ociosa há 1 min).
fn with_session(s: &mut Snapshot, n: i64, state: EpicNodeState, sess: SessionState) {
    set(s, n, |x| {
        x.state = state;
        x.session_id = Some(format!("s-{n}"));
        x.worktree = Some(format!("wt/{n}"));
    });
    s.sessions.insert(
        format!("s-{n}"),
        SessionSnap {
            state: sess,
            idle_since: (sess == SessionState::Idle).then_some(T - 60_000),
            human_input_at: None,
            waiting: None,
            running_at: None,
            started_at: None,
        },
    );
}

fn pr(n: i64, head: &str) -> PrRow {
    PrRow {
        number: 100 + n,
        work_item_id: n,
        head: format!("feat/{n}"),
        base: WIP.into(),
        state: PrState::Open,
        url: String::new(),
        updated_at: 50,
        head_sha: Some(head.into()),
    }
}

fn checks(n: i64, head: &str, conclusion: &str) -> PrChecks {
    let c = vec![PrCheck {
        name: "rust".into(),
        source: CheckSource::CheckRun,
        conclusion: Some(conclusion.into()),
        url: None,
        job_id: Some(1),
    }];
    PrChecks {
        pr_number: 100 + n,
        head: format!("feat/{n}"),
        base: WIP.into(),
        head_sha: head.into(),
        state: ct_ledger::checks_state(&c),
        checks: c,
        synced_at: 1,
        runs_etag: None,
        status_etag: None,
    }
}

/// PR aberto do nó `n` na `wip` no head `head`, checks com `conclusion`.
fn open_pr(s: &mut Snapshot, n: i64, head: &str, conclusion: &str, close: CloseState) {
    s.items.get_mut(&n).unwrap().open = Some(Closing {
        work_item_id: n,
        integration: WIP.into(),
        pr: pr(n, head),
        checks: Some(checks(n, head, conclusion)),
        feedback: Some(PrFeedback {
            pr: pr(n, head),
            read_at_updated: Some(50),
            threads: vec![],
            changes_requested: vec![],
        }),
        state: close,
    });
}

fn starts(o: &Outcome) -> Vec<i64> {
    o.actions
        .iter()
        .filter_map(|a| match a {
            Action::Start { number, .. } => Some(*number),
            _ => None,
        })
        .collect()
}

fn node_moves(o: &Outcome) -> Vec<(i64, EpicNodeState)> {
    o.actions
        .iter()
        .filter_map(|a| match a {
            Action::Node { number, to, .. } => Some((*number, *to)),
            _ => None,
        })
        .collect()
}

fn asks(o: &Outcome) -> Vec<(Option<i64>, EpicDecisionOrigin, bool)> {
    o.actions
        .iter()
        .filter_map(|a| match a {
            Action::Ask {
                number,
                origin,
                block,
                ..
            } => Some((*number, *origin, *block)),
            _ => None,
        })
        .collect()
}

fn status_to(o: &Outcome) -> Vec<(EpicRunStatus, Option<i64>)> {
    o.actions
        .iter()
        .filter_map(|a| match a {
            Action::Status { to, resume_at, .. } => Some((*to, *resume_at)),
            _ => None,
        })
        .collect()
}

// --- Pronta ---------------------------------------------------------------

#[test]
fn pronta_quando_os_bloqueantes_estao_mesclados() {
    // (bloqueante no épico mesclado?, externo pronto?) -> 12 fica pronta?
    let table = [
        (false, Some(true), false),
        (true, None, false),
        (true, Some(false), false),
        (true, Some(true), true),
    ];
    for (blocker_merged, external, ready) in table {
        let mut s = snap(
            EpicRunStatus::Executando,
            vec![pnode(11, &[]), pnode(12, &[])],
            vec![edge(12, 11), edge(12, 99)],
        );
        if blocker_merged {
            set(&mut s, 11, |x| x.state = EpicNodeState::Mesclada);
        }
        if let Some(e) = external {
            s.external.insert(99, e);
        }
        let o = decide(&s);
        assert_eq!(
            node_moves(&o).contains(&(12, EpicNodeState::Pronta)),
            ready,
            "{blocker_merged} {external:?}"
        );
    }
}

#[test]
fn pronta_que_perde_o_bloqueante_volta_a_pendente() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![pnode(11, &[]), pnode(12, &[])],
        vec![edge(12, 99)],
    );
    set(&mut s, 12, |x| x.state = EpicNodeState::Pronta);
    s.external.insert(99, false);
    let o = decide(&s);
    assert!(node_moves(&o).contains(&(12, EpicNodeState::Pendente)));
    assert!(!starts(&o).contains(&12));
}

fn external_waits(o: &Outcome) -> Vec<(i64, bool, Vec<i64>)> {
    o.actions
        .iter()
        .filter_map(|a| match a {
            Action::ExternalWait {
                number,
                waiting,
                blockers,
                ..
            } => Some((*number, *waiting, blockers.clone())),
            _ => None,
        })
        .collect()
}

/// #441: 11 → 12 → 13 e a 13 também depende da #4, fora do épico. O motor
/// grava uma vez quando a 13 passa a esperar só pela #4 e uma vez quando a
/// #4 fica pronta; entre um e outro, nada se repete.
#[test]
fn espera_externa_grava_um_evento_por_transicao() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![pnode(11, &[]), pnode(12, &[]), pnode(13, &[])],
        vec![edge(12, 11), edge(13, 12), edge(13, 4)],
    );
    s.external.insert(4, false);
    set(&mut s, 11, |x| x.state = EpicNodeState::Mesclada);
    // A 12 falta: a 13 espera um interno, sem evento.
    assert!(external_waits(&decide(&s)).is_empty());
    set(&mut s, 12, |x| x.state = EpicNodeState::Mesclada);
    let o = decide(&s);
    assert_eq!(external_waits(&o), vec![(13, true, vec![4])]);
    let Some(Action::ExternalWait { message, .. }) = o
        .actions
        .iter()
        .find(|a| matches!(a, Action::ExternalWait { .. }))
    else {
        panic!()
    };
    assert!(message.contains("acme/acme-web#4"), "{message}");
    assert!(!node_moves(&o).contains(&(13, EpicNodeState::Pronta)));
    // Já gravado: o ciclo seguinte não repete.
    s.external_waiting.insert(13);
    assert!(external_waits(&decide(&s)).is_empty());
    // A #4 ficou pronta: um evento, e a 13 fica pronta.
    s.external.insert(4, true);
    let o = decide(&s);
    assert_eq!(external_waits(&o), vec![(13, false, vec![4])]);
    assert!(node_moves(&o).contains(&(13, EpicNodeState::Pronta)));
    // Gravado o `external_ready`, nada mais.
    s.external_waiting.remove(&13);
    assert!(external_waits(&decide(&s)).is_empty());
}

/// Replanejado sem a aresta, o nó que esperava deixa de esperar: o evento
/// diz isso, sem dizer que a issue ficou pronta.
#[test]
fn espera_externa_sem_a_aresta_encerra_a_espera() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(13, &[])], vec![]);
    s.external_waiting.insert(13);
    let o = decide(&s);
    assert_eq!(external_waits(&o), vec![(13, false, vec![])]);
    let Some(Action::ExternalWait { message, .. }) = o
        .actions
        .iter()
        .find(|a| matches!(a, Action::ExternalWait { .. }))
    else {
        panic!("{o:?}")
    };
    assert!(message.contains("não espera mais"), "{message}");
}

// --- Início ---------------------------------------------------------------

#[test]
fn inicia_na_ordem_do_plano_ate_o_paralelismo() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![pnode(11, &[]), pnode(12, &[]), pnode(13, &[])],
        vec![],
    );
    let o = decide(&s);
    assert_eq!(starts(&o), vec![11, 12]);
    assert_eq!(o.blocked, Some("full"));
    let Some(Action::Start { model, effort, .. }) =
        o.actions.iter().find(|a| matches!(a, Action::Start { .. }))
    else {
        panic!()
    };
    assert_eq!(
        (model.as_str(), effort.as_deref()),
        ("sonnet", Some("medium"))
    );
    // Um nó vivo ocupa uma vaga.
    with_session(&mut s, 11, EpicNodeState::EmExecucao, SessionState::Running);
    assert_eq!(starts(&decide(&s)), vec![12]);
}

/// #398: entre as prontas, a onda vem primeiro, depois quantas sub-issues
/// o nó destrava, depois a posição. O exemplo da issue: depois do merge da
/// 11, ficam prontas 12 (onda 2), 13 e 14 (onda 1); a 14 destrava 15 e 16.
#[test]
fn inicia_por_onda_e_pelo_que_destrava() {
    let shared = &["crates/schema/"][..];
    let plan_nodes = || (11..=16).map(|n| pnode(n, shared)).collect::<Vec<_>>();
    let edges = || vec![edge(12, 11), edge(15, 14), edge(16, 14)];
    let mut s = snap(EpicRunStatus::Executando, plan_nodes(), edges());
    set(&mut s, 11, |x| x.state = EpicNodeState::Mesclada);
    let o = decide(&s);
    assert_eq!(starts(&o), vec![14]);
    for n in [12, 13, 14] {
        assert!(node_moves(&o).contains(&(n, EpicNodeState::Pronta)), "{n}");
    }
    // A ordem completa: onda 1 (14 destrava duas, 11 uma, 13 nenhuma),
    // depois a onda 2 pela posição.
    let plan = s.plan.as_ref().unwrap();
    assert_eq!(start_order(plan), vec![14, 11, 13, 12, 15, 16]);
    // Empate em tudo: a posição do plano, mesmo fora da ordem do vetor.
    let mut p = plan.clone();
    p.edges.clear();
    p.nodes.reverse();
    assert_eq!(start_order(&p), vec![11, 12, 13, 14, 15, 16]);
    // Bloqueante fora do plano não conta para a onda; ciclo vai para o fim.
    p.edges = vec![edge(11, 99), edge(12, 13), edge(13, 12)];
    assert_eq!(start_order(&p), vec![11, 14, 15, 16, 12, 13]);
}

#[test]
fn areas_sobrepostas_sem_aresta_nao_rodam_juntas() {
    // (áreas da 11, áreas da 12) -> inicia as duas?
    let table: [(&[&str], &[&str], bool); 5] = [
        (&["crates/a/"], &["crates/b/"], true),
        (&["crates/a/"], &["crates/a/src/x.rs"], false),
        (&["crates/**"], &["crates/b/"], false),
        (&[], &["crates/a/"], true),
        (&["ui/src/*.ts"], &["ui/src/main.ts"], false),
    ];
    for (a, b, both) in table {
        let s = snap(
            EpicRunStatus::Executando,
            vec![pnode(11, a), pnode(12, b)],
            vec![],
        );
        let st = starts(&decide(&s));
        assert_eq!(st.len() == 2, both, "{a:?} {b:?}");
        assert_eq!(st[0], 11);
    }
    // Com a 11 viva, a 12 sobreposta espera; a 13 livre inicia.
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![
            pnode(11, &["crates/a/"]),
            pnode(12, &["crates/a/"]),
            pnode(13, &["docs/"]),
        ],
        vec![],
    );
    s.run.max_parallel = 3;
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Running);
    assert_eq!(starts(&decide(&s)), vec![13]);
}

#[test]
fn nada_inicia_pausado_esgotado_offline_ou_com_ciclo() {
    let base = || {
        snap(
            EpicRunStatus::Executando,
            vec![pnode(11, &[]), pnode(12, &[])],
            vec![],
        )
    };
    let mut s = base();
    s.run.status = EpicRunStatus::Pausado;
    assert_eq!(
        (starts(&decide(&s)), decide(&s).blocked),
        (vec![], Some("paused"))
    );
    let mut s = base();
    s.env_online = false;
    assert_eq!(decide(&s).blocked, Some("env_offline"));
    assert!(starts(&decide(&s)).is_empty());
    let mut s = base();
    s.exhausted = Some(Exhausted {
        window: "five_hour".into(),
        resets_at: T + 3_600_000,
    });
    assert!(starts(&decide(&s)).is_empty());
    let mut s = base();
    s.plan.as_mut().unwrap().edges = vec![edge(11, 12), edge(12, 11)];
    let o = decide(&s);
    assert!(starts(&o).is_empty());
    assert_eq!(o.blocked, Some("cycle"));
    assert_eq!(o.cycle, [11, 12].into());
    let mut s = base();
    s.run.status = EpicRunStatus::AguardandoAprovacao;
    assert!(starts(&decide(&s)).is_empty());
}

#[test]
fn no_com_pedido_pendente_nao_inicia() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![pnode(11, &[]), pnode(12, &[])],
        vec![],
    );
    s.pending
        .insert((Some(11), EpicDecisionOrigin::IssueAlterada));
    assert_eq!(starts(&decide(&s)), vec![12]);
}

// --- Fechamento -----------------------------------------------------------

#[test]
fn pr_aberto_passa_o_no_para_em_pr() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmExecucao, SessionState::Running);
    open_pr(&mut s, 11, "h1", "success", CloseState::default());
    let o = decide(&s);
    assert_eq!(node_moves(&o), vec![(11, EpicNodeState::EmPr)]);
    assert!(o
        .actions
        .iter()
        .any(|a| matches!(a, Action::Node { pr: Some(111), .. })));
}

#[test]
fn ci_falho_pede_correcao_e_esgotado_pede_decisao() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Idle);
    open_pr(&mut s, 11, "h1", "failure", CloseState::default());
    let o = decide(&s);
    let Some(Action::Send {
        kind, close, text, ..
    }) = o.actions.iter().find(|a| matches!(a, Action::Send { .. }))
    else {
        panic!("{o:?}")
    };
    assert_eq!(*kind, SendKind::Feedback(FEEDBACK_CI));
    assert_eq!(close.attempts, 1);
    assert!(text.starts_with(EPIC_FEEDBACK_REQUEST), "{text}");
    // Esgotou as tentativas: pedido de decisão, nó bloqueado, sessão viva.
    open_pr(
        &mut s,
        11,
        "h2",
        "failure",
        CloseState {
            attempts: 2,
            feedback_head: Some("h1".into()),
            ..Default::default()
        },
    );
    let o = decide(&s);
    assert_eq!(
        asks(&o),
        vec![(Some(11), EpicDecisionOrigin::CiEsgotado, true)]
    );
    assert!(!o.actions.iter().any(|a| matches!(a, Action::End { .. })));
}

#[test]
fn verde_pede_merge_com_rebase_na_wip() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Idle);
    open_pr(&mut s, 11, "h1", "success", CloseState::default());
    let o = decide(&s);
    let Some(Action::Send { kind, text, .. }) =
        o.actions.iter().find(|a| matches!(a, Action::Send { .. }))
    else {
        panic!("{o:?}")
    };
    assert_eq!(*kind, SendKind::Merge);
    assert!(
        text.contains("gh pr merge 111 --rebase") && text.contains(WIP),
        "{text}"
    );
    let _ = MERGE_GREEN;
}

#[test]
fn ociosa_sem_pr_alem_do_prazo_pede_decisao() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmExecucao, SessionState::Idle);
    assert!(asks(&decide(&s)).is_empty());
    s.sessions.get_mut("s-11").unwrap().idle_since = Some(T - 31 * 60_000);
    assert_eq!(
        asks(&decide(&s)),
        vec![(Some(11), EpicDecisionOrigin::SemProgresso, true)]
    );
    s.idle_timeout_min = 0;
    assert!(asks(&decide(&s)).is_empty());
}

#[test]
fn sessao_sumida_pede_decisao_depois_da_folga() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    set(&mut s, 11, |x| {
        x.state = EpicNodeState::EmExecucao;
        x.updated_at = T - 60_000;
    });
    // Recém-iniciada, sessão ainda desconhecida: espera.
    assert!(asks(&decide(&s)).is_empty());
    set(&mut s, 11, |x| x.updated_at = T - START_GRACE_MS);
    assert_eq!(
        asks(&decide(&s)),
        vec![(Some(11), EpicDecisionOrigin::SemProgresso, true)]
    );
    // Sessão conhecida e encerrada: pede na hora.
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Exited);
    assert_eq!(asks(&decide(&s)).len(), 1);
    s.pending
        .insert((Some(11), EpicDecisionOrigin::SemProgresso));
    assert!(asks(&decide(&s)).is_empty());
}

/// #341: sessão interrompida (ambiente reiniciado) é retomada sem pedir
/// decisão, até o limite da hora; com o ambiente fora do ar, espera.
#[test]
fn sessao_interrompida_retoma_ate_o_limite() {
    let revives = |o: &Outcome| -> Vec<(i64, String)> {
        o.actions
            .iter()
            .filter_map(|a| match a {
                Action::Revive {
                    number, session_id, ..
                } => Some((*number, session_id.clone())),
                _ => None,
            })
            .collect()
    };
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Interrupted);
    let o = decide(&s);
    assert_eq!(revives(&o), vec![(11, "s-11".to_string())]);
    assert!(asks(&o).is_empty());
    // Ambiente fora do ar: nem retoma nem pede.
    s.env_online = false;
    let o = decide(&s);
    assert!(revives(&o).is_empty() && asks(&o).is_empty(), "{o:?}");
    // No limite da hora: pede decisão, como a sessão encerrada.
    s.env_online = true;
    s.revivals.insert(11, REVIVE_MAX_PER_HOUR);
    let o = decide(&s);
    assert!(revives(&o).is_empty());
    assert_eq!(
        asks(&o),
        vec![(Some(11), EpicDecisionOrigin::SemProgresso, true)]
    );
    // Encerrada (não interrompida) continua pedindo decisão.
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmExecucao, SessionState::Exited);
    assert!(revives(&decide(&s)).is_empty());
}

/// #341: a bloqueada (CI esgotado) com sessão e PR ainda ocupa as áreas e
/// a vaga; sem sessão nem PR, não.
#[test]
fn bloqueada_com_sessao_ocupa_areas_e_vaga() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![
            pnode(11, &["docs/roteiro.md"]),
            pnode(12, &["docs/roteiro.md"]),
        ],
        vec![],
    );
    with_session(&mut s, 11, EpicNodeState::Bloqueada, SessionState::Idle);
    set(&mut s, 11, |x| x.pr = Some(111));
    set(&mut s, 12, |x| x.state = EpicNodeState::Pronta);
    s.pending.insert((Some(11), EpicDecisionOrigin::CiEsgotado));
    assert!(
        starts(&decide(&s)).is_empty(),
        "áreas em comum com a bloqueada"
    );
    // Sem sobreposição, mas com o paralelismo em 1: a vaga é dela.
    s.plan.as_mut().unwrap().nodes[1].areas = vec!["ui/".into()];
    s.run.max_parallel = 1;
    assert!(starts(&decide(&s)).is_empty(), "a bloqueada ocupa a vaga");
    // Bloqueada sem sessão nem PR (esperando um bloqueante): libera.
    s.run.max_parallel = 2;
    s.plan.as_mut().unwrap().nodes[1].areas = vec!["docs/roteiro.md".into()];
    set(&mut s, 11, |x| {
        x.session_id = None;
        x.pr = None;
    });
    assert_eq!(starts(&decide(&s)), vec![12]);
}

/// #341: a sessão rodando parada num pedido ao humano (permissão) vira
/// pedido de decisão depois do prazo; respondida pelo teclado, não.
#[test]
fn sessao_esperando_o_humano_pede_decisao() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmExecucao, SessionState::Running);
    let waiting = |at: i64| Some((at, "Claude needs your permission".to_string()));
    s.sessions.get_mut("s-11").unwrap().waiting = waiting(T - 60_000);
    assert!(asks(&decide(&s)).is_empty(), "antes do prazo");
    s.sessions.get_mut("s-11").unwrap().waiting = waiting(T - WAITING_HUMAN_MS);
    let o = decide(&s);
    assert_eq!(
        asks(&o),
        vec![(Some(11), EpicDecisionOrigin::SemProgresso, true)]
    );
    let text = o
        .actions
        .iter()
        .find_map(|a| match a {
            Action::Ask { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    assert!(text.contains("needs your permission"), "{text}");
    // Já pedido: não repete.
    s.pending
        .insert((Some(11), EpicDecisionOrigin::SemProgresso));
    assert!(asks(&decide(&s)).is_empty());
    s.pending.clear();
    // Alguém respondeu no terminal depois do pedido: não pede.
    s.sessions.get_mut("s-11").unwrap().human_input_at = Some(T - 1_000);
    s.handback_at.insert(11, T);
    assert!(asks(&decide(&s)).is_empty());
}

/// #341: o pedido do motor que não chegou ao agente (a sessão seguiu
/// ociosa desde o envio) vira pedido de decisão depois do prazo.
#[test]
fn pedido_do_motor_nao_recebido_pede_decisao() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Idle);
    let sent = T - WAITING_HUMAN_MS;
    open_pr(
        &mut s,
        11,
        "abc",
        "success",
        CloseState {
            merge_head: Some("abc".into()),
            last_sent_at: Some(sent),
            ..Default::default()
        },
    );
    // Trabalhou antes do envio, não depois: pede.
    s.sessions.get_mut("s-11").unwrap().running_at = Some(sent - 60_000);
    let o = decide(&s);
    assert_eq!(
        asks(&o),
        vec![(Some(11), EpicDecisionOrigin::SemProgresso, true)]
    );
    // Pegou o texto (passou a running depois do envio): não pede.
    s.sessions.get_mut("s-11").unwrap().running_at = Some(sent + 1_000);
    assert!(asks(&decide(&s)).is_empty());
    // Ainda dentro do prazo: não pede.
    s.sessions.get_mut("s-11").unwrap().running_at = None;
    s.items
        .get_mut(&11)
        .unwrap()
        .open
        .as_mut()
        .unwrap()
        .state
        .last_sent_at = Some(T - 60_000);
    assert!(asks(&decide(&s)).is_empty());
}

// --- Merge, worktree e rebase -------------------------------------------

#[test]
fn merge_encerra_a_sessao_e_remove_o_worktree_uma_vez() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![pnode(11, &[]), pnode(12, &[])],
        vec![],
    );
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Idle);
    s.items.get_mut(&11).unwrap().merged = Some(111);
    let o = decide(&s);
    assert!(node_moves(&o).contains(&(11, EpicNodeState::Mesclada)));
    assert!(o
        .actions
        .iter()
        .any(|a| matches!(a, Action::End { number: 11, .. })));
    // Ainda com a sessão viva: não remove.
    assert!(!o
        .actions
        .iter()
        .any(|a| matches!(a, Action::RemoveWorktree { .. })));
    // Ciclo seguinte: mesclada, sessão encerrada, worktree no nó.
    set(&mut s, 11, |x| x.state = EpicNodeState::Mesclada);
    s.sessions.get_mut("s-11").unwrap().state = SessionState::Exited;
    let removes = |o: &Outcome| {
        o.actions
            .iter()
            .filter(|a| matches!(a, Action::RemoveWorktree { number: 11, .. }))
            .count()
    };
    let o = decide(&s);
    assert_eq!(removes(&o), 1);
    // O runner limpou o worktree (removido ou recusado): não pede de novo,
    // e a execução segue (a 12 inicia).
    set(&mut s, 11, |x| {
        x.worktree = None;
        x.reason = Some("mudança não commitada".into());
    });
    let o = decide(&s);
    assert_eq!(removes(&o), 0);
    assert_eq!(starts(&o), vec![12]);
}

/// #395: a sub-issue mesclada na `wip` fora do motor (nó `pendente` ou
/// `pronta`, nunca iniciado) vira `mesclada` com o PR, sem sessão a
/// encerrar, e libera quem ela bloqueia no mesmo ciclo.
#[test]
fn mesclada_fora_do_motor_vira_mesclada_de_pendente_ou_pronta() {
    for from in [EpicNodeState::Pendente, EpicNodeState::Pronta] {
        let mut s = snap(
            EpicRunStatus::Executando,
            vec![pnode(11, &[]), pnode(12, &[])],
            vec![edge(12, 11)],
        );
        set(&mut s, 11, |x| x.state = from);
        s.items.get_mut(&11).unwrap().merged = Some(13);
        let o = decide(&s);
        assert!(o.actions.iter().any(|a| matches!(
            a,
            Action::Node {
                number: 11,
                to: EpicNodeState::Mesclada,
                pr: Some(13),
                ..
            }
        )));
        assert!(!starts(&o).contains(&11), "{from}");
        assert!(!o
            .actions
            .iter()
            .any(|a| matches!(a, Action::End { number: 11, .. })));
        assert!(
            node_moves(&o).contains(&(12, EpicNodeState::Pronta)),
            "{from}"
        );
        // A transição que o motor pede é aceita.
        assert!(from.can_transition(EpicNodeState::Mesclada));
    }
}

/// #399: o evento do nó `mesclada` traz quanto o motor levou para perceber
/// o merge (a hora do merge vem do espelho).
#[test]
fn mesclada_diz_quanto_levou_para_perceber() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Idle);
    let item = s.items.get_mut(&11).unwrap();
    item.merged = Some(13);
    item.merged_at = Some(T - 15_000);
    let o = decide(&s);
    let msg = o
        .actions
        .iter()
        .find_map(|a| match a {
            Action::Node {
                to: EpicNodeState::Mesclada,
                message,
                ..
            } => Some(message.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        msg.ends_with("PR #13 mesclado na wip/10-epico (percebido 15 s depois do merge)"),
        "{msg}"
    );
}

#[test]
fn merge_pede_rebase_aos_nos_em_pr() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![
            pnode(11, &[]),
            pnode(12, &[]),
            pnode(13, &[]),
            pnode(14, &[]),
        ],
        vec![],
    );
    s.run.max_parallel = 4;
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Idle);
    s.items.get_mut(&11).unwrap().merged = Some(111);
    with_session(&mut s, 12, EpicNodeState::EmPr, SessionState::Idle);
    open_pr(&mut s, 12, "h12", "success", CloseState::default());
    with_session(&mut s, 13, EpicNodeState::EmPr, SessionState::Running);
    open_pr(&mut s, 13, "h13", "success", CloseState::default());
    with_session(&mut s, 14, EpicNodeState::Assumida, SessionState::Idle);
    open_pr(&mut s, 14, "h14", "success", CloseState::default());
    let o = decide(&s);
    let rebases: Vec<(i64, bool, String)> = o
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::Rebase {
                number,
                session_id,
                head,
                ..
            } => Some((*number, session_id.is_some(), head.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        rebases,
        vec![(12, true, "h12".into()), (13, false, "h13".into())]
    );
    // O rebase pedido segura o pedido de merge do mesmo ciclo.
    assert!(!o
        .actions
        .iter()
        .any(|a| matches!(a, Action::Send { number: 12, .. })));
}

#[test]
fn rebase_pendente_enviado_concluido_ou_em_conflito() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(12, &[])], vec![]);
    with_session(&mut s, 12, EpicNodeState::EmPr, SessionState::Idle);
    open_pr(&mut s, 12, "h12", "success", CloseState::default());
    // Pendente (sessão estava ocupada), agora ociosa: envia.
    set(&mut s, 12, |x| x.rebase_head = Some("h12".into()));
    let o = decide(&s);
    assert!(o.actions.iter().any(|a| matches!(
        a,
        Action::Rebase {
            number: 12,
            session_id: Some(_),
            ..
        }
    )));
    // Enviado e o PR não mudou: espera o prazo, depois pede decisão.
    set(&mut s, 12, |x| x.rebase_at = Some(T - 60_000));
    assert!(asks(&decide(&s)).is_empty());
    set(&mut s, 12, |x| x.rebase_at = Some(T - 31 * 60_000));
    s.sessions.get_mut("s-12").unwrap().idle_since = Some(T - 31 * 60_000);
    assert_eq!(
        asks(&decide(&s)),
        vec![(Some(12), EpicDecisionOrigin::ConflitoRebase, true)]
    );
    // Head novo: rebase feito.
    open_pr(&mut s, 12, "h12b", "success", CloseState::default());
    let o = decide(&s);
    assert!(o
        .actions
        .iter()
        .any(|a| matches!(a, Action::RebaseDone { number: 12 })));
}

// --- Assumida -------------------------------------------------------------

#[test]
fn assumida_nao_recebe_nada_nem_e_encerrada() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::Assumida, SessionState::Idle);
    s.sessions.get_mut("s-11").unwrap().idle_since = Some(T - 300 * 60_000);
    open_pr(&mut s, 11, "h1", "failure", CloseState::default());
    let o = decide(&s);
    assert!(o.actions.is_empty(), "{o:?}");
    // Assumida ocupa vaga e áreas.
    assert_eq!(o.blocked, None);
    // O merge ainda marca o nó, sem encerrar a sessão.
    s.items.get_mut(&11).unwrap().merged = Some(111);
    let o = decide(&s);
    assert_eq!(node_moves(&o), vec![(11, EpicNodeState::Mesclada)]);
    assert!(!o.actions.iter().any(|a| matches!(a, Action::End { .. })));
}

// --- Orçamento, pausa e estacionamento ----------------------------------

#[test]
fn janela_esgotada_estaciona_com_margem_de_5_min() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![pnode(11, &[]), pnode(12, &[])],
        vec![],
    );
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Idle);
    with_session(&mut s, 12, EpicNodeState::EmExecucao, SessionState::Running);
    let resets = T + 3_600_000;
    s.exhausted = Some(Exhausted {
        window: "five_hour".into(),
        resets_at: resets,
    });
    let o = decide(&s);
    assert_eq!(
        status_to(&o),
        vec![(EpicRunStatus::Estacionado, Some(resets + 5 * 60_000))]
    );
    // A ociosa estaciona; a que roda termina o turno.
    assert_eq!(node_moves(&o), vec![(11, EpicNodeState::Estacionada)]);
    assert!(!o.actions.iter().any(|a| matches!(a, Action::Send { .. })));
}

#[test]
fn estacionada_retoma_so_depois_de_resets_mais_5_min() {
    let resets = T - 3_600_000;
    let resume = resets + RESUME_MARGIN_MS;
    // (agora, janela ainda esgotada?) -> status, reagendou?
    let table = [
        (resume - 1, false, vec![], false),
        (
            resume,
            false,
            vec![(EpicRunStatus::Executando, None)],
            false,
        ),
        (resume + 10, true, vec![], true),
    ];
    for (now, still, want, reschedule) in table {
        let mut s = snap(
            EpicRunStatus::Estacionado,
            vec![pnode(11, &[]), pnode(12, &[])],
            vec![],
        );
        s.run.resume_at = Some(resume);
        s.now = now;
        with_session(&mut s, 11, EpicNodeState::Estacionada, SessionState::Idle);
        if still {
            s.exhausted = Some(Exhausted {
                window: "seven_day".into(),
                resets_at: now + 86_400_000,
            });
        }
        let o = decide(&s);
        assert_eq!(status_to(&o), want, "{now}");
        assert_eq!(
            o.actions
                .iter()
                .any(|a| matches!(a, Action::Reschedule { .. })),
            reschedule
        );
        // Retoma antes de iniciar nó novo: nada inicia no ciclo.
        assert!(starts(&o).is_empty());
        let unparked = o.actions.iter().any(|a| {
            matches!(
                a,
                Action::Unpark {
                    number: 11,
                    via: ResumeVia::Continue,
                    ..
                }
            )
        });
        assert_eq!(unparked, !want.is_empty());
    }
}

#[test]
fn pausa_manual_nao_retoma_com_o_reset() {
    let mut s = snap(
        EpicRunStatus::Pausado,
        vec![pnode(11, &[]), pnode(12, &[])],
        vec![],
    );
    s.run.resume_at = None;
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Idle);
    with_session(&mut s, 12, EpicNodeState::Estacionada, SessionState::Idle);
    let o = decide(&s);
    assert!(status_to(&o).is_empty());
    assert_eq!(node_moves(&o), vec![(11, EpicNodeState::Estacionada)]);
    assert!(!o.actions.iter().any(|a| matches!(a, Action::Unpark { .. })));
    // Retomada pelo desenvolvedor (status executando): os estacionados
    // voltam; a sessão encerrada volta com resume.
    s.run.status = EpicRunStatus::Executando;
    s.sessions.get_mut("s-12").unwrap().state = SessionState::Exited;
    let o = decide(&s);
    assert!(o.actions.iter().any(|a| matches!(
        a,
        Action::Unpark {
            number: 12,
            via: ResumeVia::Resume,
            ..
        }
    )));
}

// --- Sub-issue alterada e integração ------------------------------------

#[test]
fn sub_issue_alterada_pede_decisao_uma_vez() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmExecucao, SessionState::Running);
    s.items.get_mut(&11).unwrap().fingerprint = Some("outra".into());
    assert_eq!(
        asks(&decide(&s)),
        vec![(Some(11), EpicDecisionOrigin::IssueAlterada, false)]
    );
    s.pending
        .insert((Some(11), EpicDecisionOrigin::IssueAlterada));
    assert!(asks(&decide(&s)).is_empty());
}

/// #397: a impressão congelada no formato antigo (com `updated_at`) é
/// regravada no formato novo sem pedir decisão, mesmo que o valor difira.
#[test]
fn impressao_antiga_e_migrada_sem_pedir_decisao() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmExecucao, SessionState::Running);
    s.plan.as_mut().unwrap().nodes[0].fingerprint = Some("0123456789abcdef".into());
    let o = decide(&s);
    assert!(asks(&o).is_empty());
    let migrated: Vec<_> = o
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::MigrateFingerprint {
                number,
                fingerprint,
                ..
            } => Some((*number, fingerprint.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(migrated, vec![(11, "e2:f11")]);
}

/// #397: sem impressão atual (espelho ainda sem o hash do corpo), nada é
/// migrado nem perguntado.
#[test]
fn sem_impressao_atual_nada_migra_nem_pergunta() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmExecucao, SessionState::Running);
    s.plan.as_mut().unwrap().nodes[0].fingerprint = Some("0123456789abcdef".into());
    s.items.get_mut(&11).unwrap().fingerprint = None;
    let o = decide(&s);
    assert!(asks(&o).is_empty());
    assert!(!o
        .actions
        .iter()
        .any(|a| matches!(a, Action::MigrateFingerprint { .. })));
}

/// #397: impressão no formato novo e igual à atual não pergunta nem migra
/// (comentário e PR ligado não mudam a impressão).
#[test]
fn impressao_igual_nao_pergunta_nem_migra() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmExecucao, SessionState::Running);
    let o = decide(&s);
    assert!(asks(&o).is_empty());
    assert!(!o
        .actions
        .iter()
        .any(|a| matches!(a, Action::MigrateFingerprint { .. })));
}

#[test]
fn todas_mescladas_vai_para_integrando() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![pnode(11, &[]), pnode(12, &[])],
        vec![],
    );
    set(&mut s, 11, |x| x.state = EpicNodeState::Mesclada);
    with_session(&mut s, 12, EpicNodeState::EmPr, SessionState::Idle);
    assert!(status_to(&decide(&s)).is_empty());
    s.items.get_mut(&12).unwrap().merged = Some(112);
    assert_eq!(
        status_to(&decide(&s)),
        vec![(EpicRunStatus::Integrando, None)]
    );
}

#[test]
fn sem_plano_aprovado_nada_acontece() {
    let mut s = snap(EpicRunStatus::Planejando, vec![pnode(11, &[])], vec![]);
    s.plan = None;
    let o = decide(&s);
    assert!(o.actions.is_empty());
    let mut s = snap(EpicRunStatus::Cancelado, vec![pnode(11, &[])], vec![]);
    s.items.get_mut(&11).unwrap().merged = Some(111);
    assert!(decide(&s).actions.is_empty());
}

// --- Assumida pela entrada humana (#301) --------------------------------

#[test]
fn entrada_humana_assume_e_o_handback_devolve() {
    let mut s = snap(EpicRunStatus::Executando, vec![pnode(11, &[])], vec![]);
    with_session(&mut s, 11, EpicNodeState::EmPr, SessionState::Idle);
    s.sessions.get_mut("s-11").unwrap().idle_since = Some(T - 300 * 60_000);
    open_pr(&mut s, 11, "h1", "failure", CloseState::default());
    s.sessions.get_mut("s-11").unwrap().human_input_at = Some(T - 1_000);
    let o = decide(&s);
    assert_eq!(node_moves(&o), vec![(11, EpicNodeState::Assumida)]);
    // Nada vai à sessão no mesmo ciclo, nem pedido de decisão.
    assert!(!o
        .actions
        .iter()
        .any(|a| matches!(a, Action::Send { .. } | Action::Ask { .. })));
    // Devolvido depois da entrada: o motor volta a dirigir (pede correção).
    s.handback_at.insert(11, T - 500);
    let o = decide(&s);
    assert!(node_moves(&o).is_empty());
    assert!(o.actions.iter().any(|a| matches!(a, Action::Send { .. })));
    // Assumida não volta a "assumir".
    set(&mut s, 11, |x| x.state = EpicNodeState::Assumida);
    s.handback_at.clear();
    assert!(node_moves(&decide(&s)).is_empty());
}

// --- Integração (#302) -----------------------------------------------------

/// Execução em `status` com as duas sub-issues mescladas.
fn integrating(status: EpicRunStatus) -> Snapshot {
    let mut s = snap(status, vec![pnode(11, &[]), pnode(12, &[])], vec![]);
    for n in [11, 12] {
        set(&mut s, n, |x| x.state = EpicNodeState::Mesclada);
    }
    s
}

fn epic_pr(s: &mut Snapshot, head: &str, conclusion: &str, close: CloseState) {
    let mut c = Closing {
        work_item_id: 10,
        integration: "develop".into(),
        pr: pr(10, head),
        checks: Some(checks(10, head, conclusion)),
        feedback: None,
        state: close,
    };
    c.pr.base = "develop".into();
    c.pr.head = WIP.into();
    c.feedback = Some(PrFeedback {
        pr: c.pr.clone(),
        read_at_updated: Some(50),
        threads: vec![],
        changes_requested: vec![],
    });
    s.integration.open = Some(c);
}

fn integ_session(s: &mut Snapshot, state: SessionState, idle_min: i64) {
    s.run.integration_session = Some("s-int".into());
    s.integration.session = Some(SessionSnap {
        state,
        idle_since: (state == SessionState::Idle).then_some(T - idle_min * 60_000),
        human_input_at: None,
        waiting: None,
        running_at: None,
        started_at: None,
    });
}

fn has(o: &Outcome, f: impl Fn(&Action) -> bool) -> bool {
    o.actions.iter().any(f)
}

#[test]
fn integracao_inicia_a_sessao_e_espera_o_pr() {
    let s = integrating(EpicRunStatus::Executando);
    assert_eq!(
        status_to(&decide(&s)),
        vec![(EpicRunStatus::Integrando, None)]
    );
    let mut s = integrating(EpicRunStatus::Integrando);
    assert!(has(&decide(&s), |a| matches!(
        a,
        Action::StartIntegration { .. }
    )));
    // Ambiente offline ou janela esgotada: espera.
    s.env_online = false;
    assert!(!has(&decide(&s), |a| matches!(
        a,
        Action::StartIntegration { .. }
    )));
    // Sessão viva: nada; sessão que terminou: limpa para reiniciar.
    let mut s = integrating(EpicRunStatus::Integrando);
    integ_session(&mut s, SessionState::Running, 0);
    assert!(decide(&s).actions.is_empty());
    integ_session(&mut s, SessionState::Exited, 0);
    assert!(has(&decide(&s), |a| matches!(
        a,
        Action::ClearIntegration { .. }
    )));
}

#[test]
fn pr_do_epico_aguarda_o_merge_sem_pedir_e_devolve_o_ci() {
    let mut s = integrating(EpicRunStatus::Integrando);
    integ_session(&mut s, SessionState::Idle, 1);
    epic_pr(&mut s, "e1", "success", CloseState::default());
    let o = decide(&s);
    assert_eq!(status_to(&o), vec![(EpicRunStatus::AguardandoMerge, None)]);
    // Verde, mesmo ociosa há muito: nem merge, nem pedido de decisão.
    s.run.status = EpicRunStatus::AguardandoMerge;
    integ_session(&mut s, SessionState::Idle, 600);
    let o = decide(&s);
    assert!(
        !has(&o, |a| matches!(
            a,
            Action::IntegrationSend { .. } | Action::Send { .. } | Action::Ask { .. }
        )),
        "{o:?}"
    );
    // CI falho: correção à sessão de integração.
    integ_session(&mut s, SessionState::Idle, 1);
    epic_pr(&mut s, "e2", "failure", CloseState::default());
    let o = decide(&s);
    let Some(Action::IntegrationSend { text, close, .. }) = o
        .actions
        .iter()
        .find(|a| matches!(a, Action::IntegrationSend { .. }))
    else {
        panic!("{o:?}")
    };
    assert!(text.starts_with(EPIC_FEEDBACK_REQUEST));
    assert_eq!(close.attempts, 1);
    // Esgotou: pedido de decisão da execução (sem nó).
    epic_pr(
        &mut s,
        "e3",
        "failure",
        CloseState {
            attempts: 2,
            feedback_head: Some("e2".into()),
            ..Default::default()
        },
    );
    assert_eq!(
        asks(&decide(&s)),
        vec![(None, EpicDecisionOrigin::CiEsgotado, false)]
    );
}

/// #400: a sessão de integração parada sem avisar vira o pedido
/// `sem_progresso` da execução.
#[test]
fn sessao_de_integracao_parada_pede_decisao() {
    let ask = (None, EpicDecisionOrigin::SemProgresso, false);
    // Esperando o humano (permissão): pede depois de 5 min, não antes.
    let mut s = integrating(EpicRunStatus::Integrando);
    integ_session(&mut s, SessionState::Running, 0);
    s.integration.session.as_mut().unwrap().waiting = Some((T - 4 * 60_000, "permissão".into()));
    assert!(asks(&decide(&s)).is_empty());
    s.integration.session.as_mut().unwrap().waiting = Some((T - 5 * 60_000, "permissão".into()));
    assert_eq!(asks(&decide(&s)), vec![ask]);
    // Já pendente: não repete.
    s.pending.insert((None, EpicDecisionOrigin::SemProgresso));
    assert!(asks(&decide(&s)).is_empty());
    // Respondido pelo teclado depois do pedido: não pede.
    s.pending.clear();
    s.integration.session.as_mut().unwrap().human_input_at = Some(T - 60_000);
    assert!(asks(&decide(&s)).is_empty());
    // Ociosa sem abrir o PR: 15 min.
    let mut s = integrating(EpicRunStatus::Integrando);
    integ_session(&mut s, SessionState::Idle, 14);
    assert!(asks(&decide(&s)).is_empty());
    integ_session(&mut s, SessionState::Idle, 15);
    assert_eq!(asks(&decide(&s)), vec![ask]);
    // Com o PR aberto a ociosidade é a espera do CI e do merge: não pede.
    epic_pr(&mut s, "e1", "success", CloseState::default());
    s.run.status = EpicRunStatus::AguardandoMerge;
    integ_session(&mut s, SessionState::Idle, 600);
    assert!(asks(&decide(&s)).is_empty());
    // Mas o pedido de permissão parado vale com o PR aberto.
    integ_session(&mut s, SessionState::Running, 0);
    s.integration.session.as_mut().unwrap().waiting = Some((T - 6 * 60_000, String::new()));
    assert_eq!(asks(&decide(&s)), vec![ask]);
    // Respondido (assumir) há 1 min: os prazos contam da resposta.
    s.stall_floor = T - 60_000;
    assert!(asks(&decide(&s)).is_empty());
}

#[test]
fn sessao_parada_prazos_e_teto() {
    let x = |state, idle_min: i64, started_min: i64| SessionSnap {
        state,
        idle_since: (state == SessionState::Idle).then_some(T - idle_min * 60_000),
        human_input_at: None,
        waiting: None,
        running_at: None,
        started_at: Some(T - started_min * 60_000),
    };
    let stall = |x: &SessionSnap, floor, idle, max| run_session_stall(T, x, "r", floor, idle, max);
    let max = Some(PLAN_SESSION_MAX_MS);
    // Rodando e dentro do teto: segue.
    assert!(stall(&x(SessionState::Running, 0, 59), 0, true, max).is_none());
    // Teto de duração, mesmo rodando; sem teto, não.
    assert!(stall(&x(SessionState::Running, 0, 60), 0, true, max)
        .unwrap()
        .contains("60 min"));
    assert!(stall(&x(SessionState::Running, 0, 600), 0, true, None).is_none());
    // Ociosa: 15 min, e só com `check_idle`.
    assert!(stall(&x(SessionState::Idle, 14, 20), 0, true, max).is_none());
    assert!(stall(&x(SessionState::Idle, 15, 20), 0, true, max).is_some());
    assert!(stall(&x(SessionState::Idle, 15, 20), 0, false, max).is_none());
    // Depois de "assumir", os prazos recomeçam da resposta.
    assert!(stall(&x(SessionState::Idle, 90, 90), T - 60_000, true, max).is_none());
    assert!(stall(&x(SessionState::Idle, 90, 90), T - 15 * 60_000, true, max).is_some());
}

#[test]
fn merge_do_epico_conclui_e_fechado_sem_merge_recomeca() {
    let mut s = integrating(EpicRunStatus::AguardandoMerge);
    integ_session(&mut s, SessionState::Idle, 1);
    s.integration.merged = Some(20);
    // #396: primeiro a sessão de integração termina; a conclusão vem depois.
    let o = decide(&s);
    assert_eq!(status_to(&o), vec![]);
    assert!(has(&o, |a| matches!(a, Action::EndIntegration { .. })));
    // Sessão já parada também é encerrada (o `integration_ended` sai).
    integ_session(&mut s, SessionState::Exited, 0);
    let o = decide(&s);
    assert_eq!(status_to(&o), vec![]);
    assert!(has(&o, |a| matches!(a, Action::EndIntegration { .. })));
    // Sem a sessão: conclui.
    s.run.integration_session = None;
    s.integration.session = None;
    let o = decide(&s);
    assert_eq!(status_to(&o), vec![(EpicRunStatus::Concluido, None)]);
    assert!(!has(&o, |a| matches!(a, Action::EndIntegration { .. })));
    // Em integrando, com o PR mesclado no mesmo ciclo: passa por
    // aguardando_merge e encerra a sessão, sem concluir ainda.
    let mut s = integrating(EpicRunStatus::Integrando);
    integ_session(&mut s, SessionState::Running, 0);
    s.integration.merged = Some(20);
    let o = decide(&s);
    assert_eq!(status_to(&o), vec![(EpicRunStatus::AguardandoMerge, None)]);
    assert!(has(&o, |a| matches!(a, Action::EndIntegration { .. })));
    // PR fechado sem merge: volta a integrando.
    let mut s = integrating(EpicRunStatus::AguardandoMerge);
    integ_session(&mut s, SessionState::Running, 0);
    assert_eq!(
        status_to(&decide(&s)),
        vec![(EpicRunStatus::Integrando, None)]
    );
}

// --- Propostas e sub-issues fora do plano (#444) --------------------------

fn resolves(o: &Outcome) -> Vec<(Option<i64>, EpicDecisionOrigin)> {
    o.actions
        .iter()
        .filter_map(|a| match a {
            Action::Resolve { number, origin, .. } => Some((*number, *origin)),
            _ => None,
        })
        .collect()
}

/// Plano aprovado com a 11 mesclada e a proposta "Migração" ainda sem issue
/// (nó provisório -1), que a 12 espera.
fn with_proposal() -> Snapshot {
    let mut prov = pnode(-1, &["db/"]);
    prov.fingerprint = None;
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![pnode(11, &[]), prov, pnode(12, &[])],
        vec![edge(12, -1)],
    );
    // O provisório não tem nó na execução nem item no espelho.
    s.nodes.retain(|n| n.number > 0);
    s.items.remove(&-1);
    set(&mut s, 11, |x| x.state = EpicNodeState::Mesclada);
    s.plan.as_mut().unwrap().proposals = vec![EpicProposal {
        kind: "nova".into(),
        title: "Migração".into(),
        model: Some("sonnet".into()),
        position: Some(1),
        reason: "faltou".into(),
        blocks: vec![12],
        ..Default::default()
    }];
    s
}

/// O provisório segura quem espera por ele e a integração; criada a issue
/// (o provisório vira o número real), o dependente fica pronto e inicia.
#[test]
fn proposta_sem_issue_segura_o_dependente_e_a_integracao() {
    let mut s = with_proposal();
    let o = decide(&s);
    assert!(starts(&o).is_empty(), "{o:?}");
    assert!(node_moves(&o).is_empty(), "{o:?}");
    assert!(status_to(&o).is_empty());
    // Mesmo com tudo o mais mesclado, nada de integração.
    set(&mut s, 12, |x| x.state = EpicNodeState::Mesclada);
    assert!(status_to(&decide(&s)).is_empty());
    // Criada como #40 e mesclada: a 12 (pendente) fica pronta e inicia.
    let mut s = with_proposal();
    let plan = s.plan.as_mut().unwrap();
    plan.nodes[1].number = 40;
    plan.edges = vec![edge(12, 40)];
    plan.proposals[0].issue = Some(40);
    s.nodes.push(node(40, EpicNodeState::Mesclada));
    let o = decide(&s);
    assert_eq!(node_moves(&o), vec![(12, EpicNodeState::Pronta)]);
    assert_eq!(starts(&o), vec![12]);
}

/// Proposta sem issue além do prazo, sem pedido: `proposta_falhou`; o
/// prazo conta da aprovação ou da última resposta; pedido pendente sem
/// proposta pendente é encerrado.
#[test]
fn proposta_parada_vira_pedido_e_o_pedido_obsoleto_fecha() {
    let mut s = with_proposal();
    s.plan.as_mut().unwrap().approved_at = Some(T - PROPOSAL_GRACE_MS + 1);
    assert!(asks(&decide(&s)).is_empty());
    s.plan.as_mut().unwrap().approved_at = Some(T - PROPOSAL_GRACE_MS);
    let o = decide(&s);
    assert_eq!(
        asks(&o),
        vec![(None, EpicDecisionOrigin::PropostaFalhou, false)]
    );
    let text = o
        .actions
        .iter()
        .find_map(|a| match a {
            Action::Ask { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        text.contains("\"Migração\" (a criação não terminou)"),
        "{text}"
    );
    // Com o erro gravado, o texto traz o erro.
    s.plan.as_mut().unwrap().proposals[0].error = Some("403".into());
    let o = decide(&s);
    assert!(
        o.actions
            .iter()
            .any(|a| matches!(a, Action::Ask { text, .. } if text.contains("(403)"))),
        "{o:?}"
    );
    // Replanejando: o plano novo decide, sem pedido.
    s.run.status = EpicRunStatus::Replanejando;
    assert!(asks(&decide(&s)).is_empty());
    s.run.status = EpicRunStatus::Executando;
    // Respondida há pouco: o prazo recomeça.
    s.proposal_floor = T - 60_000;
    assert!(asks(&decide(&s)).is_empty());
    // Pendente: não pergunta de novo nem encerra.
    s.proposal_floor = 0;
    s.pending.insert((None, EpicDecisionOrigin::PropostaFalhou));
    let o = decide(&s);
    assert!(asks(&o).is_empty() && resolves(&o).is_empty(), "{o:?}");
    // Ignorada: o pedido pendente fecha.
    s.plan.as_mut().unwrap().proposals[0].ignored = true;
    assert_eq!(
        resolves(&decide(&s)),
        vec![(None, EpicDecisionOrigin::PropostaFalhou)]
    );
}

/// Sub-issue aberta fora do plano: pedido em `executando`, uma vez; a
/// integração espera; fora do conjunto, o pedido pendente fecha.
#[test]
fn sub_issue_fora_do_plano_pede_decisao_e_segura_a_integracao() {
    let mut s = snap(
        EpicRunStatus::Executando,
        vec![pnode(11, &[]), pnode(12, &[])],
        vec![],
    );
    set(&mut s, 11, |x| x.state = EpicNodeState::Mesclada);
    set(&mut s, 12, |x| x.state = EpicNodeState::Mesclada);
    s.outside = [13].into();
    let o = decide(&s);
    assert_eq!(
        asks(&o),
        vec![(Some(13), EpicDecisionOrigin::IssueForaDoPlano, false)]
    );
    assert!(status_to(&o).is_empty(), "{o:?}");
    s.pending
        .insert((Some(13), EpicDecisionOrigin::IssueForaDoPlano));
    let o = decide(&s);
    assert!(asks(&o).is_empty() && status_to(&o).is_empty(), "{o:?}");
    // Respondida (ignorar/fechar) ou fechada no espelho: sai do conjunto, o
    // pedido pendente fecha e a integração começa.
    s.outside.clear();
    let o = decide(&s);
    assert_eq!(
        resolves(&o),
        vec![(Some(13), EpicDecisionOrigin::IssueForaDoPlano)]
    );
    assert_eq!(status_to(&o), vec![(EpicRunStatus::Integrando, None)]);
    // Replanejando ou pausada: não pergunta.
    for st in [EpicRunStatus::Replanejando, EpicRunStatus::Pausado] {
        let mut s = snap(st, vec![pnode(11, &[])], vec![]);
        s.outside = [13].into();
        assert!(asks(&decide(&s)).is_empty(), "{st}");
    }
}

/// A volta do estacionamento com tudo mesclado e sub-issue fora do plano
/// vai a `executando`, não à integração.
#[test]
fn retomada_com_sub_issue_fora_do_plano_volta_a_executar() {
    let mut s = snap(EpicRunStatus::Estacionado, vec![pnode(11, &[])], vec![]);
    set(&mut s, 11, |x| x.state = EpicNodeState::Mesclada);
    s.run.resume_at = Some(T - 1);
    s.outside = [13].into();
    assert_eq!(
        status_to(&decide(&s)),
        vec![(EpicRunStatus::Executando, None)]
    );
    s.outside.clear();
    assert_eq!(
        status_to(&decide(&s)),
        vec![(EpicRunStatus::Integrando, None)]
    );
}
