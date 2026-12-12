//! Execução de épico (#296, épico #295): estado persistente do motor que
//! executa as sub-issues de um épico a partir de um plano aprovado
//! (migração 46). A decisão fica em `cthubd::epic_run`; aqui só se guarda.
//!
//! - **Execução** ([`EpicRun`]): uma ativa por épico (índice único parcial),
//!   várias por ambiente, cada uma com o seu paralelismo.
//! - **Plano** ([`EpicPlan`]): versionado. A sessão de plano grava um
//!   rascunho ([`Hub::save_epic_plan_draft`]); a aprovação
//!   ([`Hub::approve_epic_plan`]) congela a versão, inclusive as arestas, que
//!   no rascunho são as vivas de `autopilot_dependency` (análise e
//!   correções manuais). A execução guarda a versão em vigor.
//! - **Nó** ([`EpicNode`]): o estado de cada sub-issue na execução. `assumida`
//!   e `estacionada` guardam o estado anterior para voltar a ele.
//! - **Pedidos de decisão** ([`EpicDecision`]) e **eventos**
//!   ([`EpicRunEvent`]) do motor.

use super::Hub;
use crate::model::IssueAgent;
use crate::BlockerInput;
use crate::{LedgerError, Result};
use ct_core::{
    normalize_areas, EpicDecisionOrigin, EpicNodeState, EpicPlanState, EpicRunStatus,
    EPIC_RUN_PARALLEL_CEILING, EPIC_RUN_PARALLEL_DEFAULT,
};
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Sub-issues por plano.
pub const EPIC_PLAN_MAX_NODES: usize = 200;
/// Propostas de sub-issue nova ou dividida por plano.
pub const EPIC_PLAN_MAX_PROPOSALS: usize = 50;
/// Justificativa de um nó, título de proposta: no máximo isto.
const SHORT_MAX_CHARS: usize = 500;
/// Resumo do plano, corpo de proposta, texto de pedido: no máximo isto.
const LONG_MAX_CHARS: usize = 4000;

/// Uma execução de épico.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicRun {
    pub id: i64,
    pub project_id: i64,
    pub owner: String,
    pub repo: String,
    /// Número do épico no rastreador.
    pub epic: i64,
    /// Ambiente onde as sessões rodam.
    pub env_id: String,
    pub status: EpicRunStatus,
    /// Versão do plano aprovado em vigor; `None` = nenhuma aprovada ainda.
    pub plan_version: Option<i64>,
    /// Sessões de sub-issue vivas ao mesmo tempo.
    pub max_parallel: u32,
    /// A sessão de integração roda o `/code-review`.
    pub code_review: bool,
    /// Quem disparou a execução.
    pub started_by: String,
    /// Sessão de plano em andamento (a única que grava o rascunho); `None`
    /// = nenhuma.
    pub plan_session: Option<String>,
    /// Modelo e esforço da sessão de plano; `None` = o padrão do hub.
    #[serde(default)]
    pub plan_model: Option<String>,
    #[serde(default)]
    pub plan_effort: Option<String>,
    /// Sessão de integração em andamento (#302); `None` = nenhuma.
    #[serde(default)]
    pub integration_session: Option<String>,
    /// Piso do PR de integração (#396): o maior número de PR do épico já
    /// fechado ou mesclado quando a execução nasceu. Um PR `wip → base`
    /// mesclado com número até ele é de uma execução anterior e não conclui
    /// esta. `None` = sem piso (execução anterior à coluna, ou épico sem PR).
    #[serde(default)]
    pub integration_pr_floor: Option<i64>,
    /// Motivo da pausa ou do estacionamento.
    pub paused_reason: Option<String>,
    /// Estacionada: quando o motor retoma (ms).
    pub resume_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Concluída ou cancelada em.
    pub ended_at: Option<i64>,
}

/// O que é preciso para criar uma execução ([`Hub::create_epic_run`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEpicRun {
    pub project_id: i64,
    pub epic: i64,
    pub env_id: String,
    pub started_by: String,
    /// `None` = [`EPIC_RUN_PARALLEL_DEFAULT`].
    pub max_parallel: Option<u32>,
    /// Modelo e esforço da sessão de plano; `None` = o padrão do hub.
    pub plan_model: Option<String>,
    pub plan_effort: Option<String>,
}

/// Uma sub-issue no plano.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicPlanNode {
    pub number: i64,
    /// Ordem sugerida (0 = primeira).
    pub position: i64,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Caminhos ou globs que a sub-issue toca, normalizados
    /// ([`ct_core::normalize_area`]).
    pub areas: Vec<String>,
    /// Justificativa curta.
    pub reason: String,
    /// Impressão digital da sub-issue na aprovação
    /// ([`crate::issue_fingerprint`]); `None` no rascunho.
    pub fingerprint: Option<String>,
}

/// Aresta do plano: `number` é bloqueada por `blocker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicPlanEdge {
    pub number: i64,
    pub blocker: i64,
    pub reason: String,
    /// `analysis` ou `manual`.
    pub source: String,
}

/// Um bloqueante de proposta (#444): uma issue que já existe (do épico ou
/// de fora) ou outra proposta do mesmo plano, pelo índice em `proposals`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicProposalBlocker {
    #[serde(default)]
    pub number: Option<i64>,
    /// Índice da outra proposta (0 = a primeira).
    #[serde(default)]
    pub proposal: Option<u32>,
    #[serde(default)]
    pub reason: String,
}

/// Proposta da sessão de plano: sub-issue nova (`nova`) ou parte de uma
/// existente dividida (`dividir`, com `from`). Só é criada depois da
/// aprovação. Traz os campos de um nó (#444): na aprovação vira um nó do
/// plano com número provisório ([`proposal_slot`]), trocado pelo número da
/// issue quando ela é criada.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicProposal {
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// `dividir`: a sub-issue dividida (precisa estar no plano).
    #[serde(default)]
    pub from: Option<i64>,
    /// `dividir`: a original fica no plano, bloqueada pelas partes (o que
    /// sobrar dela roda depois). Sem isso, ela sai do plano.
    #[serde(default)]
    pub keep_original: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Caminhos ou globs normalizados, como os do nó.
    #[serde(default)]
    pub areas: Vec<String>,
    /// O que precisa estar mesclado antes dela.
    #[serde(default)]
    pub blocked_by: Vec<EpicProposalBlocker>,
    /// Sub-issues do plano que esperam por ela.
    #[serde(default)]
    pub blocks: Vec<i64>,
    /// Posição sugerida na ordem do plano, na escala dos nós: entra antes
    /// do nó que está nela (0 = antes do primeiro; o total de nós = no fim).
    #[serde(default)]
    pub position: Option<i64>,
    /// Justificativa curta.
    #[serde(default)]
    pub reason: String,
    /// Depois da aprovação: a issue criada.
    #[serde(default)]
    pub issue: Option<i64>,
    /// Depois da aprovação: por que a criação falhou (a última tentativa).
    #[serde(default)]
    pub error: Option<String>,
    /// Depois da aprovação: o desenvolvedor seguiu sem ela.
    #[serde(default)]
    pub ignored: bool,
}

impl EpicProposal {
    /// Aprovada e ainda sem issue nem desistência: o plano espera por ela.
    pub fn is_pending(&self) -> bool {
        self.issue.is_none() && !self.ignored
    }
}

/// Número provisório da proposta `i` (0 = a primeira) no plano aprovado,
/// até a issue existir (#444): negativo, nunca o de uma issue.
pub fn proposal_slot(i: usize) -> i64 {
    -(i as i64) - 1
}

/// A proposta de um número provisório ([`proposal_slot`]); `None` = número
/// de issue.
pub fn proposal_of_slot(n: i64) -> Option<usize> {
    (n < 0).then(|| (-(n + 1)) as usize)
}

/// O plano com as propostas aplicadas (#444): o que a aprovação congela e a
/// tela de aprovação mostra.
///
/// - cada proposta não ignorada vira um nó (o número da issue criada ou o
///   provisório), com as arestas de `blocked_by` (bloqueante proposta =
///   o número dela; proposta ignorada = sem aresta) e de `blocks`;
/// - `dividir` sem `keep_original`: a original sai, as arestas dela somem e
///   as que apontavam para ela passam para cada parte; com `keep_original`,
///   ela fica, bloqueada por todas as partes. Partes todas ignoradas = a
///   original fica como estava;
/// - a ordem junta nós e propostas por `position` (empate: a proposta
///   antes do nó, e entre propostas a ordem delas) e renumera de 0.
///
/// Índice de proposta fora da lista é ignorado (o `check_draft` recusa).
pub fn apply_epic_proposals(
    nodes: &[EpicPlanNode],
    edges: &[EpicPlanEdge],
    proposals: &[EpicProposal],
) -> (Vec<EpicPlanNode>, Vec<EpicPlanEdge>) {
    let number_of = |i: usize| -> Option<i64> {
        let p = proposals.get(i)?;
        (!p.ignored).then(|| p.issue.unwrap_or_else(|| proposal_slot(i)))
    };
    // Original dividida -> (partes vivas, fica no plano).
    let mut split: BTreeMap<i64, (Vec<i64>, bool)> = BTreeMap::new();
    for (i, p) in proposals.iter().enumerate() {
        if let (true, Some(f), Some(n)) = (p.kind == "dividir", p.from, number_of(i)) {
            let e = split.entry(f).or_default();
            e.0.push(n);
            e.1 |= p.keep_original;
        }
    }
    let gone = |n: i64| split.get(&n).is_some_and(|(_, keep)| !keep);
    let mut keyed: Vec<(i64, u8, usize, EpicPlanNode)> = nodes
        .iter()
        .filter(|n| !gone(n.number))
        .enumerate()
        .map(|(i, n)| (n.position, 1, i, n.clone()))
        .collect();
    let mut out_edges: Vec<EpicPlanEdge> = edges.to_vec();
    for (i, p) in proposals.iter().enumerate() {
        let Some(n) = number_of(i) else {
            continue;
        };
        keyed.push((
            p.position.unwrap_or(i64::MAX),
            0,
            i,
            EpicPlanNode {
                number: n,
                position: 0,
                model: p.model.clone(),
                effort: p.effort.clone(),
                areas: p.areas.clone(),
                reason: p.reason.clone(),
                fingerprint: None,
            },
        ));
        for b in &p.blocked_by {
            let blocker = match (b.number, b.proposal) {
                (Some(x), _) => Some(x),
                (None, Some(j)) => number_of(j as usize),
                (None, None) => None,
            };
            if let Some(blocker) = blocker {
                out_edges.push(EpicPlanEdge {
                    number: n,
                    blocker,
                    reason: b.reason.clone(),
                    source: crate::DEP_SOURCE_ANALYSIS.into(),
                });
            }
        }
        for b in &p.blocks {
            out_edges.push(EpicPlanEdge {
                number: *b,
                blocker: n,
                reason: format!("espera a proposta \"{}\"", p.title),
                source: crate::DEP_SOURCE_ANALYSIS.into(),
            });
        }
    }
    let mut rerouted = Vec::with_capacity(out_edges.len());
    for e in out_edges {
        if gone(e.number) {
            continue;
        }
        match split.get(&e.blocker) {
            Some((parts, false)) => {
                for part in parts {
                    rerouted.push(EpicPlanEdge {
                        blocker: *part,
                        ..e.clone()
                    });
                }
            }
            _ => rerouted.push(e),
        }
    }
    for (from, (parts, keep)) in &split {
        if *keep {
            for part in parts {
                rerouted.push(EpicPlanEdge {
                    number: *from,
                    blocker: *part,
                    reason: "dividida: o que sobrar roda depois das partes".into(),
                    source: crate::DEP_SOURCE_ANALYSIS.into(),
                });
            }
        }
    }
    let mut seen = BTreeSet::new();
    rerouted.retain(|e| e.number != e.blocker && seen.insert((e.number, e.blocker)));
    rerouted.sort_by_key(|e| (e.number, e.blocker));
    keyed.sort_by_key(|k| (k.0, k.1, k.2));
    let nodes = keyed
        .into_iter()
        .enumerate()
        .map(|(i, (_, _, _, n))| EpicPlanNode {
            position: i as i64,
            ..n
        })
        .collect();
    (nodes, rerouted)
}

/// Uma versão do plano.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicPlan {
    pub run_id: i64,
    pub version: i64,
    pub state: EpicPlanState,
    pub summary: String,
    /// Nós na ordem sugerida.
    pub nodes: Vec<EpicPlanNode>,
    /// Rascunho: as arestas vivas do projeto entre os nós; aprovado ou
    /// substituído: as congeladas na aprovação.
    pub edges: Vec<EpicPlanEdge>,
    pub proposals: Vec<EpicProposal>,
    /// Sessão de plano que gravou a versão.
    pub session_id: Option<String>,
    pub created_at: i64,
    pub approved_at: Option<i64>,
    pub approved_by: Option<String>,
}

/// Um nó do plano como a sessão de plano o grava.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicPlanNodeInput {
    pub number: i64,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub areas: Vec<String>,
    #[serde(default)]
    pub reason: String,
}

/// Rascunho do plano ([`Hub::save_epic_plan_draft`]). A ordem de `nodes` é
/// a ordem sugerida.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicPlanDraft {
    pub nodes: Vec<EpicPlanNodeInput>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub proposals: Vec<EpicProposal>,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Uma sub-issue do plano como a sessão de plano a grava (#299): o nó e as
/// issues que a bloqueiam.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicPlanSessionNode {
    #[serde(flatten)]
    pub node: EpicPlanNodeInput,
    #[serde(default)]
    pub blocked_by: Vec<BlockerInput>,
}

/// O plano da sessão de plano (`epic_set_plan`, #299).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicPlanSessionInput {
    pub nodes: Vec<EpicPlanSessionNode>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub proposals: Vec<EpicProposal>,
}

/// A aprovação de uma versão ([`Hub::approve_epic_plan`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpicApproval {
    /// A versão vista pela pessoa: precisa ser o rascunho mais recente.
    pub version: i64,
    pub approved_by: String,
    pub max_parallel: u32,
    pub code_review: bool,
    /// Impressão digital de cada sub-issue agora, congelada com o plano
    /// (as que faltarem ficam sem).
    pub fingerprints: BTreeMap<i64, String>,
}

/// O estado de uma sub-issue na execução.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicNode {
    pub run_id: i64,
    pub number: i64,
    pub state: EpicNodeState,
    /// Em `assumida` ou `estacionada`: o estado para onde volta.
    pub prev_state: Option<EpicNodeState>,
    pub session_id: Option<String>,
    pub worktree: Option<String>,
    pub pr: Option<i64>,
    /// Tentativas de correção do CI já pedidas.
    pub attempts: u32,
    /// Desde quando a pessoa assumiu a sessão.
    pub assumed_since: Option<i64>,
    /// Motivo do estado (bloqueio, remoção do worktree recusada...).
    pub reason: Option<String>,
    /// Head do PR quando o motor pediu o rebase (depois de um merge na
    /// `wip`); `None` = nenhum pedido pendente.
    pub rebase_head: Option<String>,
    /// Quando o pedido de rebase foi enviado à sessão; `None` com
    /// `rebase_head` = ainda por enviar.
    pub rebase_at: Option<i64>,
    pub updated_at: i64,
}

/// Mudança nos campos do nó além do estado. `None` = não mexe; `Some(None)`
/// = limpa.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EpicNodePatch {
    pub session_id: Option<Option<String>>,
    pub worktree: Option<Option<String>>,
    pub pr: Option<Option<i64>>,
    pub attempts: Option<u32>,
    pub reason: Option<Option<String>>,
    pub rebase_head: Option<Option<String>>,
    pub rebase_at: Option<Option<i64>>,
}

/// A sessão de um nó ([`Hub::epic_session_info`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpicSessionInfo {
    pub state: ct_core::SessionState,
    /// Ociosa desde (vale com `state` = `idle`).
    pub idle_since: i64,
    pub cwd: String,
    /// Último evento de estado da sessão (os hooks do agente).
    pub last_event_at: i64,
    /// Quando a sessão começou (ms, relógio do ambiente).
    pub started_at: i64,
}

/// Resposta do pedido que o próprio motor encerrou: a sub-issue foi
/// mesclada (#341). Não é uma das opções do pedido.
pub const DECISION_RESOLVED: &str = "resolvido";
/// Quem responde o pedido encerrado pelo motor.
pub const DECISION_BY_ENGINE: &str = "motor";

/// Um pedido de decisão ao desenvolvedor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicDecision {
    pub id: i64,
    pub run_id: i64,
    /// Sub-issue do pedido; `None` = da execução inteira.
    pub number: Option<i64>,
    pub origin: EpicDecisionOrigin,
    pub text: String,
    pub options: Vec<String>,
    /// `None` = pendente.
    pub answer: Option<String>,
    pub created_at: i64,
    pub answered_at: Option<i64>,
    pub answered_by: Option<String>,
}

/// Um evento do motor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicRunEvent {
    /// Ignorado ao gravar.
    pub id: i64,
    pub run_id: i64,
    pub at: i64,
    pub kind: String,
    pub number: Option<i64>,
    /// Código estável do motivo.
    pub reason: Option<String>,
    /// Texto para a pessoa (pt-BR).
    pub message: String,
}

/// Nível de uma linha do log do motor ([`EpicRunLog`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum EpicRunLogLevel {
    Aviso,
    /// O ciclo da execução falhou: o motor não avança.
    Erro,
}

impl EpicRunLogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            EpicRunLogLevel::Aviso => "aviso",
            EpicRunLogLevel::Erro => "erro",
        }
    }
}

impl std::str::FromStr for EpicRunLogLevel {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        match s {
            "aviso" => Ok(EpicRunLogLevel::Aviso),
            "erro" => Ok(EpicRunLogLevel::Erro),
            o => Err(format!("nível de log inválido: {o}")),
        }
    }
}

/// Uma linha do log do motor de uma execução (#395): o aviso ou erro do
/// ciclo, com a primeira e a última ocorrência e quantas vezes repetiu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicRunLog {
    pub id: i64,
    pub run_id: i64,
    pub level: EpicRunLogLevel,
    /// Texto do erro (pt-BR).
    pub message: String,
    pub first_at: i64,
    pub last_at: i64,
    pub count: u32,
    /// Quando o ciclo voltou a passar; `None` = ainda ativo.
    pub resolved_at: Option<i64>,
}

fn clip(s: &str, max: usize) -> String {
    let t = s.trim();
    match t.char_indices().nth(max) {
        Some((i, _)) => t[..i].to_string(),
        None => t.to_string(),
    }
}

fn enum_col<T: std::str::FromStr>(r: &Row, i: usize) -> rusqlite::Result<T>
where
    T::Err: std::fmt::Display,
{
    let s: String = r.get(i)?;
    s.parse().map_err(|e: T::Err| {
        rusqlite::Error::FromSqlConversionFailure(
            i,
            rusqlite::types::Type::Text,
            e.to_string().into(),
        )
    })
}

fn json_vec<T: serde::de::DeserializeOwned>(r: &Row, i: usize) -> rusqlite::Result<Vec<T>> {
    let s: String = r.get(i)?;
    Ok(serde_json::from_str(&s).unwrap_or_default())
}

const RUN_COLS: &str = "r.id, r.project_id, p.gh_owner, p.gh_repo, r.epic, r.env_id, r.status, \
                        r.plan_version, r.max_parallel, r.code_review, r.started_by, \
                        r.plan_session, r.paused_reason, r.resume_at, r.created_at, \
                        r.updated_at, r.ended_at, r.plan_model, r.plan_effort, \
                        r.integration_session, r.integration_pr_floor";
const RUN_FROM: &str = "epic_run r JOIN project p ON p.id = r.project_id";
const NODE_COLS: &str = "run_id, number, state, prev_state, session_id, worktree, pr, attempts, \
                         assumed_since, reason, rebase_head, rebase_at, updated_at";
const DECISION_COLS: &str = "id, run_id, number, origin, text, options, answer, created_at, \
                             answered_at, answered_by";
const ACTIVE: &str = "status NOT IN ('concluido', 'cancelado')";
const LOG_COLS: &str = "id, run_id, level, message, first_at, last_at, count, resolved_at";

fn row_to_log(r: &Row) -> rusqlite::Result<EpicRunLog> {
    Ok(EpicRunLog {
        id: r.get(0)?,
        run_id: r.get(1)?,
        level: enum_col(r, 2)?,
        message: r.get(3)?,
        first_at: r.get(4)?,
        last_at: r.get(5)?,
        count: r.get::<_, i64>(6)?.clamp(0, u32::MAX as i64) as u32,
        resolved_at: r.get(7)?,
    })
}

fn row_to_run(r: &Row) -> rusqlite::Result<EpicRun> {
    Ok(EpicRun {
        id: r.get(0)?,
        project_id: r.get(1)?,
        owner: r.get(2)?,
        repo: r.get(3)?,
        epic: r.get(4)?,
        env_id: r.get(5)?,
        status: enum_col(r, 6)?,
        plan_version: r.get(7)?,
        max_parallel: r.get::<_, i64>(8)?.clamp(1, u32::MAX as i64) as u32,
        code_review: r.get(9)?,
        started_by: r.get(10)?,
        plan_session: r.get(11)?,
        paused_reason: r.get(12)?,
        resume_at: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
        ended_at: r.get(16)?,
        plan_model: r.get(17)?,
        plan_effort: r.get(18)?,
        integration_session: r.get(19)?,
        integration_pr_floor: r.get(20)?,
    })
}

fn row_to_node(r: &Row) -> rusqlite::Result<EpicNode> {
    let prev: Option<String> = r.get(3)?;
    Ok(EpicNode {
        run_id: r.get(0)?,
        number: r.get(1)?,
        state: enum_col(r, 2)?,
        prev_state: prev.and_then(|s| s.parse().ok()),
        session_id: r.get(4)?,
        worktree: r.get(5)?,
        pr: r.get(6)?,
        attempts: r.get::<_, i64>(7)?.clamp(0, u32::MAX as i64) as u32,
        assumed_since: r.get(8)?,
        reason: r.get(9)?,
        rebase_head: r.get(10)?,
        rebase_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

fn row_to_decision(r: &Row) -> rusqlite::Result<EpicDecision> {
    Ok(EpicDecision {
        id: r.get(0)?,
        run_id: r.get(1)?,
        number: r.get(2)?,
        origin: enum_col(r, 3)?,
        text: r.get(4)?,
        options: json_vec(r, 5)?,
        answer: r.get(6)?,
        created_at: r.get(7)?,
        answered_at: r.get(8)?,
        answered_by: r.get(9)?,
    })
}

fn check_parallel(n: u32) -> Result<()> {
    if !(1..=EPIC_RUN_PARALLEL_CEILING).contains(&n) {
        return Err(LedgerError::Invalid(format!(
            "paralelismo da execução: de 1 a {EPIC_RUN_PARALLEL_CEILING}"
        )));
    }
    Ok(())
}

/// Confere e normaliza o rascunho: nós únicos e positivos (sem o próprio
/// épico), modelo e esforço aceitos, áreas normalizadas, propostas bem
/// formadas. Os textos são cortados.
fn check_draft(epic: i64, d: &EpicPlanDraft) -> Result<(Vec<EpicPlanNode>, Vec<EpicProposal>)> {
    if d.nodes.is_empty() {
        return Err(LedgerError::Invalid("plano sem sub-issues".into()));
    }
    if d.nodes.len() > EPIC_PLAN_MAX_NODES {
        return Err(LedgerError::Invalid(format!(
            "no máximo {EPIC_PLAN_MAX_NODES} sub-issues por plano"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut nodes = Vec::with_capacity(d.nodes.len());
    for (i, n) in d.nodes.iter().enumerate() {
        if n.number <= 0 || n.number == epic {
            return Err(LedgerError::Invalid(format!(
                "sub-issue inválida no plano: {}",
                n.number
            )));
        }
        if !seen.insert(n.number) {
            return Err(LedgerError::Invalid(format!(
                "sub-issue #{} repetida no plano",
                n.number
            )));
        }
        let agent = IssueAgent {
            model: n.model.clone(),
            effort: n.effort.clone(),
        };
        agent
            .validate()
            .map_err(|e| LedgerError::Invalid(format!("sub-issue #{}: {e}", n.number)))?;
        let areas = normalize_areas(&n.areas)
            .map_err(|e| LedgerError::Invalid(format!("sub-issue #{}: {e}", n.number)))?;
        nodes.push(EpicPlanNode {
            number: n.number,
            position: i as i64,
            model: n.model.clone(),
            effort: n.effort.clone(),
            areas,
            reason: clip(&n.reason, SHORT_MAX_CHARS),
            fingerprint: None,
        });
    }
    if d.proposals.len() > EPIC_PLAN_MAX_PROPOSALS {
        return Err(LedgerError::Invalid(format!(
            "no máximo {EPIC_PLAN_MAX_PROPOSALS} propostas por plano"
        )));
    }
    let total = d.proposals.len();
    let mut proposals = Vec::with_capacity(total);
    // Original dividida -> keep_original da primeira parte vista.
    let mut keeps: BTreeMap<i64, bool> = BTreeMap::new();
    for (i, p) in d.proposals.iter().enumerate() {
        let title = clip(&p.title, SHORT_MAX_CHARS);
        if title.is_empty() {
            return Err(LedgerError::Invalid(format!(
                "proposta {} sem título",
                i + 1
            )));
        }
        let bad = |m: String| LedgerError::Invalid(format!("proposta \"{title}\": {m}"));
        let from = match (p.kind.as_str(), p.from) {
            ("nova", _) => None,
            ("dividir", Some(f)) if seen.contains(&f) => Some(f),
            ("dividir", Some(f)) => {
                return Err(bad(format!(
                    "a #{f} dividida precisa estar em nodes (ela sai do plano na aprovação, ou \
                     fica bloqueada pelas partes com keep_original)"
                )))
            }
            ("dividir", None) => {
                return Err(bad("dividir precisa de from (a sub-issue dividida)".into()))
            }
            (k, _) => return Err(bad(format!("tipo inválido {k} (nova ou dividir)"))),
        };
        if let Some(f) = from {
            if *keeps.entry(f).or_insert(p.keep_original) != p.keep_original {
                return Err(bad(format!(
                    "as partes da #{f} discordam em keep_original: a original fica ou sai do \
                     plano para todas"
                )));
            }
        }
        let Some(model) = p.model.clone() else {
            return Err(bad("sem modelo (model)".into()));
        };
        IssueAgent {
            model: Some(model),
            effort: p.effort.clone(),
        }
        .validate()
        .map_err(bad)?;
        let areas = normalize_areas(&p.areas).map_err(bad)?;
        let position = match p.position {
            Some(x) if x >= 0 => x,
            Some(x) => return Err(bad(format!("posição inválida: {x}"))),
            None => return Err(bad("sem posição (position)".into())),
        };
        let reason = clip(&p.reason, SHORT_MAX_CHARS);
        if reason.is_empty() {
            return Err(bad("sem justificativa (reason)".into()));
        }
        if p.blocked_by.len() > EPIC_PLAN_MAX_NODES || p.blocks.len() > EPIC_PLAN_MAX_NODES {
            return Err(bad(format!(
                "no máximo {EPIC_PLAN_MAX_NODES} bloqueantes e {EPIC_PLAN_MAX_NODES} bloqueados"
            )));
        }
        let mut blocked_by = Vec::with_capacity(p.blocked_by.len());
        for b in &p.blocked_by {
            match (b.number, b.proposal) {
                (Some(n), None) if n > 0 && n != epic && Some(n) != from => {}
                (Some(n), None) if Some(n) == from => {
                    return Err(bad(format!("uma parte não espera a #{n} que ela divide")))
                }
                (Some(n), None) => return Err(bad(format!("bloqueante inválido: {n}"))),
                (None, Some(j)) if (j as usize) < total && j as usize != i => {}
                (None, Some(j)) => {
                    return Err(bad(format!(
                        "bloqueante inválido: proposta {j} (índice em proposals, de 0 a {}, \
                         sem a própria)",
                        total.saturating_sub(1)
                    )))
                }
                _ => {
                    return Err(bad(
                        "cada bloqueante tem number (issue) ou proposal (índice de outra \
                         proposta), não os dois"
                            .into(),
                    ))
                }
            }
            blocked_by.push(EpicProposalBlocker {
                number: b.number,
                proposal: b.proposal,
                reason: clip(&b.reason, SHORT_MAX_CHARS),
            });
        }
        let mut blocks: Vec<i64> = Vec::with_capacity(p.blocks.len());
        for n in &p.blocks {
            if !seen.contains(n) {
                return Err(bad(format!(
                    "blocks: a #{n} não está em nodes (só sub-issues do plano esperam uma \
                     proposta)"
                )));
            }
            if !blocks.contains(n) {
                blocks.push(*n);
            }
        }
        proposals.push(EpicProposal {
            kind: p.kind.clone(),
            title,
            body: clip(&p.body, LONG_MAX_CHARS),
            from,
            keep_original: from.is_some() && p.keep_original,
            model: p.model.clone(),
            effort: p.effort.clone(),
            areas,
            blocked_by,
            blocks,
            position: Some(position),
            reason,
            issue: None,
            error: None,
            ignored: false,
        });
    }
    Ok((nodes, proposals))
}

impl Hub {
    // --- execução --------------------------------------------------------

    /// Cria a execução em `planejando`. Já há uma ativa para o épico =
    /// `Conflict`.
    pub fn create_epic_run(&self, n: &NewEpicRun, now: i64) -> Result<EpicRun> {
        if n.epic <= 0 {
            return Err(LedgerError::Invalid(format!("épico inválido: {}", n.epic)));
        }
        if n.env_id.trim().is_empty() {
            return Err(LedgerError::Invalid("execução sem ambiente".into()));
        }
        let parallel = n.max_parallel.unwrap_or(EPIC_RUN_PARALLEL_DEFAULT);
        check_parallel(parallel)?;
        IssueAgent {
            model: n.plan_model.clone(),
            effort: n.plan_effort.clone(),
        }
        .validate()
        .map_err(|e| LedgerError::Invalid(format!("sessão de plano: {e}")))?;
        let live: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM project WHERE id = ?1 AND deleted_at IS NULL",
                [n.project_id],
                |r| r.get(0),
            )
            .optional()?;
        if live.is_none() {
            return Err(LedgerError::NotFound(
                "projeto",
                format!("id {}", n.project_id),
            ));
        }
        if let Some(r) = self.active_epic_run(n.project_id, n.epic)? {
            return Err(LedgerError::Conflict(format!(
                "o épico #{} já tem uma execução ativa ({})",
                n.epic, r.status
            )));
        }
        // PRs do épico que já terminaram são de execuções anteriores (#396).
        let floor: Option<i64> = self.conn.query_row(
            "SELECT max(pc.number) FROM pr_cache pc
               JOIN work_item w ON w.id = pc.work_item_id
              WHERE w.project_id = ?1 AND w.gh_number = ?2 AND pc.state <> 'open'",
            params![n.project_id, n.epic],
            |r| r.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO epic_run (project_id, epic, env_id, status, max_parallel, started_by,
                                   created_at, updated_at, plan_model, plan_effort,
                                   integration_pr_floor)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9, ?10)",
            params![
                n.project_id,
                n.epic,
                n.env_id,
                EpicRunStatus::Planejando.as_str(),
                parallel,
                n.started_by,
                now,
                n.plan_model,
                n.plan_effort,
                floor
            ],
        )?;
        self.require_epic_run(self.conn.last_insert_rowid())
    }

    pub fn epic_run(&self, id: i64) -> Result<Option<EpicRun>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {RUN_COLS} FROM {RUN_FROM} WHERE r.id = ?1"),
                [id],
                row_to_run,
            )
            .optional()?)
    }

    fn require_epic_run(&self, id: i64) -> Result<EpicRun> {
        self.epic_run(id)?
            .ok_or_else(|| LedgerError::NotFound("execução de épico", id.to_string()))
    }

    /// A execução ativa (não concluída nem cancelada) do épico.
    pub fn active_epic_run(&self, project_id: i64, epic: i64) -> Result<Option<EpicRun>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {RUN_COLS} FROM {RUN_FROM}
                     WHERE r.project_id = ?1 AND r.epic = ?2 AND r.{ACTIVE}"
                ),
                params![project_id, epic],
                row_to_run,
            )
            .optional()?)
    }

    /// Todas as execuções ativas, de todos os ambientes, por id.
    pub fn active_epic_runs(&self) -> Result<Vec<EpicRun>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {RUN_COLS} FROM {RUN_FROM} WHERE r.{ACTIVE} ORDER BY r.id"
        ))?;
        let rows = stmt.query_map([], row_to_run)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// As execuções ativas e as encerradas (concluídas ou canceladas) desde
    /// `since` (ms), das mais novas para as mais antigas (#341): o índice
    /// com o histórico.
    pub fn epic_runs_with_history(&self, since: i64) -> Result<Vec<EpicRun>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {RUN_COLS} FROM {RUN_FROM}
             WHERE r.{ACTIVE} OR r.ended_at >= ?1
             ORDER BY r.id DESC"
        ))?;
        let rows = stmt.query_map([since], row_to_run)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Sub-issues presas a uma execução ativa do projeto (#303): os nós da
    /// execução, as do plano mais recente e as filhas do épico no espelho.
    /// O piloto automático não as inicia.
    pub fn epic_run_numbers(&self, project_id: i64) -> Result<BTreeSet<i64>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT n.number FROM epic_node n JOIN epic_run r ON r.id = n.run_id
             WHERE r.project_id = ?1 AND r.{ACTIVE}
             UNION
             SELECT pn.number FROM epic_plan_node pn JOIN epic_run r ON r.id = pn.run_id
             WHERE r.project_id = ?1 AND r.{ACTIVE} AND pn.number > 0
               AND pn.version = (SELECT max(version) FROM epic_plan WHERE run_id = r.id)
             UNION
             SELECT i.gh_number FROM issue_cache i JOIN epic_run r
               ON r.project_id = i.project_id AND i.parent_number = r.epic
             WHERE r.project_id = ?1 AND r.{ACTIVE}"
        ))?;
        let rows = stmt.query_map([project_id], |r| r.get::<_, i64>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// As execuções do épico, da mais nova para a mais antiga.
    pub fn epic_runs(&self, project_id: i64, epic: i64) -> Result<Vec<EpicRun>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {RUN_COLS} FROM {RUN_FROM} WHERE r.project_id = ?1 AND r.epic = ?2
             ORDER BY r.id DESC"
        ))?;
        let rows = stmt.query_map(params![project_id, epic], row_to_run)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Muda o status da execução, recusando a transição inválida
    /// ([`EpicRunStatus::can_transition`]). Entrar em `pausado` grava o
    /// motivo; em `estacionado`, o motivo e o `resume_at` (obrigatório).
    /// Sair de um dos dois limpa os dois. Concluir ou cancelar grava o fim.
    pub fn set_epic_run_status(
        &self,
        id: i64,
        to: EpicRunStatus,
        reason: Option<&str>,
        resume_at: Option<i64>,
        now: i64,
    ) -> Result<EpicRun> {
        let tx = self.tx()?;
        let run = self.require_epic_run(id)?;
        if !run.status.can_transition(to) {
            return Err(LedgerError::Conflict(format!(
                "transição inválida da execução: {} -> {to}",
                run.status
            )));
        }
        let (reason, resume_at) = match to {
            EpicRunStatus::Pausado => (reason.map(|r| clip(r, SHORT_MAX_CHARS)), None),
            EpicRunStatus::Estacionado => {
                let Some(at) = resume_at else {
                    return Err(LedgerError::Invalid(
                        "estacionar a execução exige o resume_at".into(),
                    ));
                };
                (reason.map(|r| clip(r, SHORT_MAX_CHARS)), Some(at))
            }
            _ => (None, None),
        };
        self.conn.execute(
            "UPDATE epic_run SET status = ?2, paused_reason = ?3, resume_at = ?4,
                    updated_at = ?5, ended_at = CASE WHEN ?6 THEN ?5 ELSE ended_at END
             WHERE id = ?1",
            params![id, to.as_str(), reason, resume_at, now, to.is_terminal()],
        )?;
        // Concluída ou cancelada, nada mais a decidir: os pedidos pendentes
        // fecham com o status da execução, pelo motor (#341).
        if to.is_terminal() {
            self.conn.execute(
                "UPDATE epic_decision SET answer = ?2, answered_at = ?3, answered_by = ?4
                 WHERE run_id = ?1 AND answer IS NULL",
                params![id, to.as_str(), now, DECISION_BY_ENGINE],
            )?;
        }
        tx.commit()?;
        self.require_epic_run(id)
    }

    /// Grava (ou limpa) a sessão de plano em andamento.
    pub fn set_epic_run_plan_session(
        &self,
        id: i64,
        session: Option<&str>,
        now: i64,
    ) -> Result<EpicRun> {
        self.require_epic_run(id)?;
        self.conn.execute(
            "UPDATE epic_run SET plan_session = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, session, now],
        )?;
        self.require_epic_run(id)
    }

    /// Grava (ou limpa) a sessão de integração em andamento (#302).
    pub fn set_epic_run_integration_session(
        &self,
        id: i64,
        session: Option<&str>,
        now: i64,
    ) -> Result<EpicRun> {
        self.require_epic_run(id)?;
        self.conn.execute(
            "UPDATE epic_run SET integration_session = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, session, now],
        )?;
        self.require_epic_run(id)
    }

    /// Adia a retomada da execução estacionada (a janela renovou e esgotou
    /// de novo).
    pub fn set_epic_run_resume_at(&self, id: i64, resume_at: i64, now: i64) -> Result<EpicRun> {
        let run = self.require_epic_run(id)?;
        if run.status != EpicRunStatus::Estacionado {
            return Err(LedgerError::Conflict(format!(
                "a execução não está estacionada ({})",
                run.status
            )));
        }
        self.conn.execute(
            "UPDATE epic_run SET resume_at = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, resume_at, now],
        )?;
        self.require_epic_run(id)
    }

    /// Grava a impressão digital atual da sub-issue na versão em vigor do
    /// plano ("manter o plano" depois de a sub-issue mudar).
    pub fn set_epic_plan_fingerprint(&self, run_id: i64, number: i64, fp: &str) -> Result<()> {
        let run = self.require_epic_run(run_id)?;
        let Some(v) = run.plan_version else {
            return Err(LedgerError::Conflict(
                "a execução não tem plano aprovado".into(),
            ));
        };
        let n = self.conn.execute(
            "UPDATE epic_plan_node SET fingerprint = ?4
             WHERE run_id = ?1 AND version = ?2 AND number = ?3",
            params![run_id, v, number, fp],
        )?;
        if n == 0 {
            return Err(LedgerError::NotFound(
                "sub-issue do plano",
                format!("#{number} na versão {v}"),
            ));
        }
        Ok(())
    }

    /// Muda o paralelismo (1 a [`EPIC_RUN_PARALLEL_CEILING`]) da execução
    /// não terminada.
    pub fn set_epic_run_parallel(&self, id: i64, n: u32, now: i64) -> Result<EpicRun> {
        check_parallel(n)?;
        let run = self.require_epic_run(id)?;
        if run.status.is_terminal() {
            return Err(LedgerError::Conflict(format!(
                "a execução já terminou ({})",
                run.status
            )));
        }
        self.conn.execute(
            "UPDATE epic_run SET max_parallel = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, n, now],
        )?;
        self.require_epic_run(id)
    }

    /// Liga ou desliga o `/code-review` da integração depois da aprovação
    /// (#341). Só antes de a sessão de integração começar: ela recebe a
    /// instrução no prompt de início.
    pub fn set_epic_run_code_review(&self, id: i64, on: bool, now: i64) -> Result<EpicRun> {
        let run = self.require_epic_run(id)?;
        if run.status.is_terminal() {
            return Err(LedgerError::Conflict(format!(
                "a execução já terminou ({})",
                run.status
            )));
        }
        if run.integration_session.is_some() {
            return Err(LedgerError::Conflict(
                "a sessão de integração já começou com a escolha anterior; peça o /code-review \
                 nela pelo terminal"
                    .into(),
            ));
        }
        self.conn.execute(
            "UPDATE epic_run SET code_review = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, on, now],
        )?;
        self.require_epic_run(id)
    }

    // --- plano -----------------------------------------------------------

    /// Grava o rascunho do plano da execução em `planejando`,
    /// `replanejando` ou `aguardando_aprovacao`. O rascunho anterior ainda
    /// não aprovado é substituído (mesma versão); depois de uma aprovação, a
    /// versão é a seguinte. A execução fica em `aguardando_aprovacao`.
    pub fn save_epic_plan_draft(
        &self,
        run_id: i64,
        draft: &EpicPlanDraft,
        now: i64,
    ) -> Result<EpicPlan> {
        let tx = self.tx()?;
        let run = self.require_epic_run(run_id)?;
        if !matches!(
            run.status,
            EpicRunStatus::Planejando
                | EpicRunStatus::Replanejando
                | EpicRunStatus::AguardandoAprovacao
        ) {
            return Err(LedgerError::Conflict(format!(
                "a execução não espera plano ({})",
                run.status
            )));
        }
        let (nodes, proposals) = check_draft(run.epic, draft)?;
        let last: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT version, state FROM epic_plan WHERE run_id = ?1
                 ORDER BY version DESC LIMIT 1",
                [run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let version = match last {
            // O rascunho anterior (o que o desenvolvedor revisa ou o que ele
            // rejeitou pedindo outro plano) fica como substituído, e o novo
            // plano é outra versão (#442): aprovar a versão vista não aprova
            // um conteúdo que mudou depois.
            Some((v, s)) if s == EpicPlanState::Rascunho.as_str() => {
                self.conn.execute(
                    "UPDATE epic_plan SET state = ?3 WHERE run_id = ?1 AND version = ?2",
                    params![run_id, v, EpicPlanState::Substituido.as_str()],
                )?;
                v + 1
            }
            Some((v, _)) => v + 1,
            None => 1,
        };
        self.conn.execute(
            "INSERT INTO epic_plan (run_id, version, state, summary, proposals, session_id,
                                    created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                run_id,
                version,
                EpicPlanState::Rascunho.as_str(),
                clip(&draft.summary, LONG_MAX_CHARS),
                serde_json::to_string(&proposals).unwrap_or_else(|_| "[]".into()),
                draft.session_id,
                now
            ],
        )?;
        for n in &nodes {
            self.insert_plan_node(run_id, version, n)?;
        }
        if run.status != EpicRunStatus::AguardandoAprovacao {
            self.conn.execute(
                "UPDATE epic_run SET status = ?2, updated_at = ?3 WHERE id = ?1",
                params![run_id, EpicRunStatus::AguardandoAprovacao.as_str(), now],
            )?;
        } else {
            self.conn.execute(
                "UPDATE epic_run SET updated_at = ?2 WHERE id = ?1",
                params![run_id, now],
            )?;
        }
        tx.commit()?;
        self.epic_plan(run_id, version)?
            .ok_or_else(|| LedgerError::Corrupt("plano recém-gravado sumiu".into()))
    }

    /// Aprova o rascunho mais recente: congela as arestas ativas do projeto
    /// entre os nós e seus bloqueantes, marca a versão aprovada anterior como
    /// substituída, grava o paralelismo e o `/code-review` escolhidos, cria
    /// os nós novos (`pendente`, ou `mesclada` com o PR se a sub-issue já
    /// tem PR mesclado na `wip`, #395) e leva a execução a `executando`. Os nós
    /// fora do novo plano que ainda não começaram saem; os demais ficam. Todo
    /// nó precisa de modelo. As propostas entram como nós provisórios
    /// ([`apply_epic_proposals`], #444): quem chama cria as issues depois e
    /// troca cada provisório pelo número real ([`Hub::resolve_epic_proposal`]).
    pub fn approve_epic_plan(&self, run_id: i64, a: &EpicApproval, now: i64) -> Result<EpicRun> {
        check_parallel(a.max_parallel)?;
        let tx = self.tx()?;
        let run = self.require_epic_run(run_id)?;
        if run.status != EpicRunStatus::AguardandoAprovacao {
            return Err(LedgerError::Conflict(format!(
                "a execução não aguarda aprovação ({})",
                run.status
            )));
        }
        let Some(plan) = self.latest_epic_plan(run_id)? else {
            return Err(LedgerError::Conflict(
                "a execução ainda não tem plano".into(),
            ));
        };
        if plan.state != EpicPlanState::Rascunho || plan.version != a.version {
            return Err(LedgerError::Conflict(format!(
                "o plano mudou: a versão a aprovar é a {} ({})",
                plan.version, plan.state
            )));
        }
        // As propostas entram no plano (#444): nós provisórios até a issue
        // existir, a original dividida sai (ou fica bloqueada pelas partes).
        let (nodes, edges) = apply_epic_proposals(&plan.nodes, &plan.edges, &plan.proposals);
        if let Some(n) = nodes.iter().find(|n| n.model.is_none()) {
            return Err(LedgerError::Conflict(format!(
                "{} sem modelo: defina antes de aprovar",
                match proposal_of_slot(n.number).and_then(|i| plan.proposals.get(i)) {
                    Some(p) => format!("a proposta \"{}\"", p.title),
                    None => format!("sub-issue #{}", n.number),
                }
            )));
        }
        for e in &edges {
            self.conn.execute(
                "INSERT INTO epic_plan_edge (run_id, version, number, blocker, reason, source)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    run_id,
                    plan.version,
                    e.number,
                    e.blocker,
                    e.reason,
                    e.source
                ],
            )?;
        }
        self.conn.execute(
            "DELETE FROM epic_plan_node WHERE run_id = ?1 AND version = ?2",
            params![run_id, plan.version],
        )?;
        for n in &nodes {
            self.insert_plan_node(run_id, plan.version, n)?;
        }
        for (n, f) in &a.fingerprints {
            self.conn.execute(
                "UPDATE epic_plan_node SET fingerprint = ?4
                 WHERE run_id = ?1 AND version = ?2 AND number = ?3",
                params![run_id, plan.version, n, f],
            )?;
        }
        self.conn.execute(
            "UPDATE epic_plan SET state = ?2 WHERE run_id = ?1 AND state = ?3",
            params![
                run_id,
                EpicPlanState::Substituido.as_str(),
                EpicPlanState::Aprovado.as_str()
            ],
        )?;
        self.conn.execute(
            "UPDATE epic_plan SET state = ?3, approved_at = ?4, approved_by = ?5
             WHERE run_id = ?1 AND version = ?2",
            params![
                run_id,
                plan.version,
                EpicPlanState::Aprovado.as_str(),
                now,
                a.approved_by
            ],
        )?;
        // Os provisórios ganham nó na execução quando a issue existir
        // ([`Hub::resolve_epic_proposal`]).
        let numbers: BTreeSet<i64> = nodes.iter().map(|n| n.number).filter(|n| *n > 0).collect();
        for node in self.epic_nodes(run_id)? {
            let idle = matches!(
                node.state,
                EpicNodeState::Pendente | EpicNodeState::Pronta | EpicNodeState::Bloqueada
            ) && node.session_id.is_none();
            if !numbers.contains(&node.number) && idle {
                self.conn.execute(
                    "DELETE FROM epic_node WHERE run_id = ?1 AND number = ?2",
                    params![run_id, node.number],
                )?;
            }
        }
        let merged = self.merged_in_wip(&run, &numbers)?;
        for n in &numbers {
            self.conn.execute(
                "INSERT INTO epic_node (run_id, number, state, updated_at)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT (run_id, number) DO NOTHING",
                params![run_id, n, EpicNodeState::Pendente.as_str(), now],
            )?;
            // Já mesclada na `wip` fora do motor (#395): nasce `mesclada`.
            // Só o nó parado e sem sessão; o com sessão o motor encerra.
            if let Some(pr) = merged.get(n) {
                self.conn.execute(
                    "UPDATE epic_node SET state = ?3, prev_state = NULL, assumed_since = NULL,
                            pr = ?4, updated_at = ?5
                     WHERE run_id = ?1 AND number = ?2 AND session_id IS NULL
                       AND state IN ('pendente', 'pronta', 'bloqueada')",
                    params![run_id, n, EpicNodeState::Mesclada.as_str(), pr, now],
                )?;
            }
        }
        self.conn.execute(
            "UPDATE epic_run SET status = ?2, plan_version = ?3, max_parallel = ?4,
                    code_review = ?5, updated_at = ?6
             WHERE id = ?1",
            params![
                run_id,
                EpicRunStatus::Executando.as_str(),
                plan.version,
                a.max_parallel,
                a.code_review,
                now
            ],
        )?;
        tx.commit()?;
        self.require_epic_run(run_id)
    }

    fn insert_plan_node(&self, run_id: i64, version: i64, n: &EpicPlanNode) -> Result<()> {
        self.conn.execute(
            "INSERT INTO epic_plan_node (run_id, version, number, position, model, effort,
                                         areas, reason, fingerprint)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                run_id,
                version,
                n.number,
                n.position,
                n.model,
                n.effort,
                serde_json::to_string(&n.areas).unwrap_or_else(|_| "[]".into()),
                n.reason,
                n.fingerprint
            ],
        )?;
        Ok(())
    }

    /// As sub-issues de `numbers` com PR mesclado na `wip` da execução (a
    /// branch do work item do épico), com o PR mais recente; vazio sem
    /// `wip`.
    fn merged_in_wip(&self, run: &EpicRun, numbers: &BTreeSet<i64>) -> Result<BTreeMap<i64, i64>> {
        let mut out = BTreeMap::new();
        let Some(wip) = self
            .find_work_item(&run.owner, &run.repo, run.epic)?
            .and_then(|w| w.branch)
        else {
            return Ok(out);
        };
        for n in numbers {
            let Some(w) = self.find_work_item(&run.owner, &run.repo, *n)? else {
                continue;
            };
            if let Some(pr) = self
                .prs_for_work_item(w.id)?
                .into_iter()
                .filter(|pr| pr.state == ct_core::PrState::Merged && pr.base == wip)
                .map(|pr| pr.number)
                .max()
            {
                out.insert(*n, pr);
            }
        }
        Ok(out)
    }

    /// Muda o modelo e o esforço de uma sub-issue no rascunho do plano
    /// (a aprovação, #304). Só no rascunho: a versão aprovada não muda.
    /// Número provisório ([`proposal_slot`]) = o da proposta (#444).
    pub fn set_epic_plan_node_agent(
        &self,
        run_id: i64,
        number: i64,
        agent: &IssueAgent,
    ) -> Result<EpicPlan> {
        agent.validate().map_err(LedgerError::Invalid)?;
        let Some(mut plan) = self.latest_epic_plan(run_id)? else {
            return Err(LedgerError::Conflict(
                "a execução ainda não tem plano".into(),
            ));
        };
        if plan.state != EpicPlanState::Rascunho {
            return Err(LedgerError::Conflict(
                "só o rascunho do plano muda; a versão aprovada fica como está".into(),
            ));
        }
        if let Some(i) = proposal_of_slot(number) {
            let Some(p) = plan.proposals.get_mut(i) else {
                return Err(LedgerError::NotFound(
                    "proposta do plano",
                    format!("{}", i + 1),
                ));
            };
            p.model = agent.model.clone();
            p.effort = agent.effort.clone();
            self.save_epic_proposals(run_id, plan.version, &plan.proposals)?;
            return self
                .epic_plan(run_id, plan.version)?
                .ok_or_else(|| LedgerError::Corrupt("plano sumiu".into()));
        }
        let n = self.conn.execute(
            "UPDATE epic_plan_node SET model = ?4, effort = ?5
             WHERE run_id = ?1 AND version = ?2 AND number = ?3",
            params![run_id, plan.version, number, agent.model, agent.effort],
        )?;
        if n == 0 {
            return Err(LedgerError::NotFound(
                "sub-issue do plano",
                format!("#{number}"),
            ));
        }
        self.epic_plan(run_id, plan.version)?
            .ok_or_else(|| LedgerError::Corrupt("plano sumiu".into()))
    }

    /// Uma versão do plano.
    pub fn epic_plan(&self, run_id: i64, version: i64) -> Result<Option<EpicPlan>> {
        let head = self
            .conn
            .query_row(
                "SELECT pl.state, pl.summary, pl.proposals, pl.session_id, pl.created_at,
                        pl.approved_at, pl.approved_by, r.project_id
                 FROM epic_plan pl JOIN epic_run r ON r.id = pl.run_id
                 WHERE pl.run_id = ?1 AND pl.version = ?2",
                params![run_id, version],
                |r| {
                    Ok((
                        EpicPlan {
                            run_id,
                            version,
                            state: enum_col(r, 0)?,
                            summary: r.get(1)?,
                            nodes: vec![],
                            edges: vec![],
                            proposals: json_vec(r, 2)?,
                            session_id: r.get(3)?,
                            created_at: r.get(4)?,
                            approved_at: r.get(5)?,
                            approved_by: r.get(6)?,
                        },
                        r.get::<_, i64>(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((mut plan, project_id)) = head else {
            return Ok(None);
        };
        let mut stmt = self.conn.prepare(
            "SELECT number, position, model, effort, areas, reason, fingerprint FROM epic_plan_node
             WHERE run_id = ?1 AND version = ?2 ORDER BY position, number",
        )?;
        plan.nodes = stmt
            .query_map(params![run_id, version], |r| {
                Ok(EpicPlanNode {
                    number: r.get(0)?,
                    position: r.get(1)?,
                    model: r.get(2)?,
                    effort: r.get(3)?,
                    areas: json_vec(r, 4)?,
                    reason: r.get(5)?,
                    fingerprint: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        // Plano aprovado antes do #444: as propostas não viraram nós, e a
        // aprovação antiga já as criou (ou pediu a criação à mão). Sem o nó
        // provisório, a proposta não espera issue: tentar de novo duplicaria
        // a issue, e a criada volta como sub-issue fora do plano.
        if plan.approved_at.is_some() {
            let numbers: BTreeSet<i64> = plan.nodes.iter().map(|n| n.number).collect();
            for (i, p) in plan.proposals.iter_mut().enumerate() {
                if p.is_pending() && !numbers.contains(&proposal_slot(i)) {
                    p.ignored = true;
                }
            }
        }
        plan.edges = if plan.state == EpicPlanState::Rascunho {
            let numbers: BTreeSet<i64> = plan.nodes.iter().map(|n| n.number).collect();
            self.autopilot_dependencies(project_id)?
                .into_iter()
                .filter(|e| !e.removed && numbers.contains(&e.number))
                .map(|e| EpicPlanEdge {
                    number: e.number,
                    blocker: e.blocker,
                    reason: e.reason,
                    source: e.source,
                })
                .collect()
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT number, blocker, reason, source FROM epic_plan_edge
                 WHERE run_id = ?1 AND version = ?2 ORDER BY number, blocker",
            )?;
            let rows = stmt.query_map(params![run_id, version], |r| {
                Ok(EpicPlanEdge {
                    number: r.get(0)?,
                    blocker: r.get(1)?,
                    reason: r.get(2)?,
                    source: r.get(3)?,
                })
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        Ok(Some(plan))
    }

    /// A versão mais recente do plano (rascunho ou aprovada).
    pub fn latest_epic_plan(&self, run_id: i64) -> Result<Option<EpicPlan>> {
        let v: Option<i64> = self.conn.query_row(
            "SELECT max(version) FROM epic_plan WHERE run_id = ?1",
            [run_id],
            |r| r.get(0),
        )?;
        match v {
            Some(v) => self.epic_plan(run_id, v),
            None => Ok(None),
        }
    }

    /// Sub-issues do épico no espelho do projeto (abertas ou fechadas).
    pub fn epic_sub_issues(&self, project_id: i64, epic: i64) -> Result<BTreeSet<i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT gh_number FROM issue_cache WHERE project_id = ?1 AND parent_number = ?2",
        )?;
        let rows = stmt.query_map(params![project_id, epic], |r| r.get::<_, i64>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Grava o plano da sessão de plano (#299): recusa nó fora das
    /// sub-issues do épico; substitui as arestas de análise de todas as
    /// sub-issues do épico pelas informadas (as manuais ficam) e grava o
    /// rascunho ([`Hub::save_epic_plan_draft`]) com a sessão. A detecção de
    /// ciclo fica com quem chama (o `cthubd`, com o grafo efetivo).
    pub fn save_epic_plan_from_session(
        &self,
        run_id: i64,
        input: &EpicPlanSessionInput,
        session_id: &str,
        now: i64,
    ) -> Result<EpicPlan> {
        let run = self.require_epic_run(run_id)?;
        let subs = self.epic_sub_issues(run.project_id, run.epic)?;
        let outside: Vec<String> = input
            .nodes
            .iter()
            .map(|n| n.node.number)
            .filter(|n| !subs.contains(n))
            .map(|n| format!("#{n}"))
            .collect();
        if !outside.is_empty() {
            let known: Vec<String> = subs.iter().map(|n| format!("#{n}")).collect();
            return Err(LedgerError::Invalid(format!(
                "fora do épico #{}: {} (sub-issues do épico: {})",
                run.epic,
                outside.join(", "),
                if known.is_empty() {
                    "nenhuma no espelho".to_string()
                } else {
                    known.join(", ")
                }
            )));
        }
        let draft = EpicPlanDraft {
            nodes: input.nodes.iter().map(|n| n.node.clone()).collect(),
            summary: input.summary.clone(),
            proposals: input.proposals.clone(),
            session_id: Some(session_id.to_string()),
        };
        // Valida antes de mexer nas arestas.
        check_draft(run.epic, &draft)?;
        let tx = self.tx()?;
        for n in &subs {
            self.conn.execute(
                "DELETE FROM autopilot_dependency
                 WHERE project_id = ?1 AND number = ?2 AND source = 'analysis'",
                params![run.project_id, n],
            )?;
        }
        for n in &input.nodes {
            self.insert_analysis_edges(run.project_id, n.node.number, &n.blocked_by, now)?;
        }
        let plan = self.save_epic_plan_draft(run_id, &draft, now)?;
        tx.commit()?;
        Ok(plan)
    }

    fn save_epic_proposals(
        &self,
        run_id: i64,
        version: i64,
        proposals: &[EpicProposal],
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE epic_plan SET proposals = ?3 WHERE run_id = ?1 AND version = ?2",
            params![
                run_id,
                version,
                serde_json::to_string(proposals).unwrap_or_else(|_| "[]".into())
            ],
        )?;
        Ok(())
    }

    /// O resultado da criação da proposta `index` da versão `version`
    /// (#444). Criada como #n: o número provisório vira `n` nos nós e nas
    /// arestas da versão e, na versão em vigor de uma execução ativa, a
    /// sub-issue ganha o nó `pendente`. Falhou: grava o erro e o provisório
    /// fica. Proposta já criada ou ignorada não muda. Devolve como ficou.
    pub fn resolve_epic_proposal(
        &self,
        run_id: i64,
        version: i64,
        index: usize,
        result: std::result::Result<i64, String>,
        now: i64,
    ) -> Result<EpicProposal> {
        let tx = self.tx()?;
        let run = self.require_epic_run(run_id)?;
        let Some(mut plan) = self.epic_plan(run_id, version)? else {
            return Err(LedgerError::NotFound(
                "plano",
                format!("v{version} da execução {run_id}"),
            ));
        };
        let Some(p) = plan.proposals.get_mut(index) else {
            return Err(LedgerError::NotFound(
                "proposta do plano",
                format!("{} da v{version}", index + 1),
            ));
        };
        if !p.is_pending() {
            return Ok(p.clone());
        }
        match result {
            Ok(n) if n > 0 => {
                let slot = proposal_slot(index);
                p.issue = Some(n);
                p.error = None;
                self.conn.execute(
                    "UPDATE epic_plan_node SET number = ?4
                     WHERE run_id = ?1 AND version = ?2 AND number = ?3",
                    params![run_id, version, slot, n],
                )?;
                self.conn.execute(
                    "UPDATE epic_plan_edge SET number = ?4
                     WHERE run_id = ?1 AND version = ?2 AND number = ?3",
                    params![run_id, version, slot, n],
                )?;
                self.conn.execute(
                    "UPDATE epic_plan_edge SET blocker = ?4
                     WHERE run_id = ?1 AND version = ?2 AND blocker = ?3",
                    params![run_id, version, slot, n],
                )?;
                if run.plan_version == Some(version) && !run.status.is_terminal() {
                    self.conn.execute(
                        "INSERT INTO epic_node (run_id, number, state, updated_at)
                         VALUES (?1, ?2, ?3, ?4) ON CONFLICT (run_id, number) DO NOTHING",
                        params![run_id, n, EpicNodeState::Pendente.as_str(), now],
                    )?;
                }
            }
            Ok(n) => {
                return Err(LedgerError::Invalid(format!(
                    "número de issue inválido: {n}"
                )))
            }
            Err(m) => p.error = Some(clip(&m, LONG_MAX_CHARS)),
        }
        let out = p.clone();
        self.save_epic_proposals(run_id, version, &plan.proposals)?;
        tx.commit()?;
        Ok(out)
    }

    /// "Ignorar" o pedido `proposta_falhou` (#444): as propostas da versão em
    /// vigor ainda sem issue saem do plano (o nó provisório e as arestas
    /// dele), e a execução segue sem elas. A original dividida (sem
    /// `keep_original`) que ficou sem nenhuma parte não volta ao plano: o
    /// motor a mostra como fora do plano, e quem esperava pelas partes passa
    /// a esperar por ela, para não iniciar sem o escopo dela.
    /// Devolve os títulos das propostas ignoradas.
    pub fn ignore_pending_epic_proposals(&self, run_id: i64) -> Result<Vec<String>> {
        let tx = self.tx()?;
        let run = self.require_epic_run(run_id)?;
        let Some(v) = run.plan_version else {
            return Ok(vec![]);
        };
        let Some(mut plan) = self.epic_plan(run_id, v)? else {
            return Ok(vec![]);
        };
        let mut titles = Vec::new();
        // Original dividida -> quem esperava pelas partes ignoradas.
        let mut waiting: BTreeMap<i64, Vec<EpicPlanEdge>> = BTreeMap::new();
        for (i, p) in plan.proposals.iter_mut().enumerate() {
            if !p.is_pending() {
                continue;
            }
            p.ignored = true;
            titles.push(p.title.clone());
            let slot = proposal_slot(i);
            if let (true, false, Some(from)) = (p.kind == "dividir", p.keep_original, p.from) {
                let deps = waiting.entry(from).or_default();
                deps.extend(
                    plan.edges
                        .iter()
                        .filter(|e| e.blocker == slot && e.number > 0)
                        .cloned(),
                );
            }
            self.conn.execute(
                "DELETE FROM epic_plan_node WHERE run_id = ?1 AND version = ?2 AND number = ?3",
                params![run_id, v, slot],
            )?;
            self.conn.execute(
                "DELETE FROM epic_plan_edge WHERE run_id = ?1 AND version = ?2
                   AND (number = ?3 OR blocker = ?3)",
                params![run_id, v, slot],
            )?;
        }
        for (from, deps) in waiting {
            let alive = plan
                .proposals
                .iter()
                .any(|p| p.kind == "dividir" && p.from == Some(from) && !p.ignored);
            if alive {
                continue;
            }
            for e in deps {
                self.conn.execute(
                    "INSERT INTO epic_plan_edge (run_id, version, number, blocker, reason, source)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (run_id, version, number, blocker) DO NOTHING",
                    params![run_id, v, e.number, from, e.reason, e.source],
                )?;
            }
        }
        self.save_epic_proposals(run_id, v, &plan.proposals)?;
        tx.commit()?;
        Ok(titles)
    }

    /// A issue que uma tentativa anterior de criar a proposta `index` da
    /// versão `version` deixou no GitHub sem gravar no plano (#444: o hub
    /// caiu entre a criação e a gravação): sub-issue aberta do épico no
    /// espelho, com o título da proposta, atualizada depois da aprovação e
    /// fora do plano, da execução e das outras propostas. `None` = nenhuma.
    pub fn epic_proposal_orphan(
        &self,
        run_id: i64,
        version: i64,
        index: usize,
    ) -> Result<Option<i64>> {
        let run = self.require_epic_run(run_id)?;
        let Some(plan) = self.epic_plan(run_id, version)? else {
            return Ok(None);
        };
        let (Some(p), Some(approved)) = (plan.proposals.get(index), plan.approved_at) else {
            return Ok(None);
        };
        let mut known: BTreeSet<i64> = plan.nodes.iter().map(|n| n.number).collect();
        known.extend(self.epic_nodes(run_id)?.into_iter().map(|n| n.number));
        known.extend(plan.proposals.iter().filter_map(|x| x.issue));
        let mut stmt = self.conn.prepare(
            "SELECT gh_number FROM issue_cache
             WHERE project_id = ?1 AND parent_number = ?2 AND state = 'open'
               AND title = ?3 AND updated_at >= ?4
             ORDER BY gh_number",
        )?;
        let rows = stmt.query_map(params![run.project_id, run.epic, p.title, approved], |r| {
            r.get::<_, i64>(0)
        })?;
        let found: Vec<i64> = rows.collect::<rusqlite::Result<_>>()?;
        Ok(found
            .into_iter()
            .find(|n| *n != run.epic && !known.contains(n)))
    }

    /// As sub-issues abertas do épico no espelho que estão fora do plano em
    /// vigor (#444): sem nó no plano nem na execução, sem resposta `ignorar`
    /// ou `fechar` a um `issue_fora_do_plano` nesta execução e sem ser a
    /// original dividida de uma proposta ainda viva (criada ou pendente).
    /// Vazio sem plano aprovado.
    pub fn epic_outside_plan(&self, run_id: i64) -> Result<BTreeSet<i64>> {
        let run = self.require_epic_run(run_id)?;
        let Some(v) = run.plan_version else {
            return Ok(BTreeSet::new());
        };
        let Some(plan) = self.epic_plan(run_id, v)? else {
            return Ok(BTreeSet::new());
        };
        let mut known: BTreeSet<i64> = plan.nodes.iter().map(|n| n.number).collect();
        known.extend(self.epic_nodes(run_id)?.into_iter().map(|n| n.number));
        for p in plan.proposals.iter().filter(|p| !p.ignored) {
            known.extend(p.issue);
            if p.kind == "dividir" {
                known.extend(p.from);
            }
        }
        known.extend(
            self.epic_decisions(run_id, false)?
                .into_iter()
                .filter(|d| {
                    d.origin == EpicDecisionOrigin::IssueForaDoPlano
                        && matches!(d.answer.as_deref(), Some("ignorar" | "fechar"))
                })
                .filter_map(|d| d.number),
        );
        let mut stmt = self.conn.prepare(
            "SELECT gh_number FROM issue_cache
             WHERE project_id = ?1 AND parent_number = ?2 AND state = 'open'",
        )?;
        let rows = stmt.query_map(params![run.project_id, run.epic], |r| r.get::<_, i64>(0))?;
        let open: BTreeSet<i64> = rows.collect::<rusqlite::Result<_>>()?;
        Ok(open
            .into_iter()
            .filter(|n| *n != run.epic && !known.contains(n))
            .collect())
    }

    /// Encerra pelo motor o pedido pendente `origin` de `number` (`None` = da
    /// execução), que deixou de valer (#444): a sub-issue fora do plano foi
    /// fechada ou entrou no plano, a proposta que falhou foi resolvida.
    /// `None` = nenhum pendente.
    pub fn resolve_pending_epic_decision(
        &self,
        run_id: i64,
        number: Option<i64>,
        origin: EpicDecisionOrigin,
        now: i64,
    ) -> Result<Option<EpicDecision>> {
        let id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM epic_decision
                 WHERE run_id = ?1 AND number IS ?2 AND origin = ?3 AND answer IS NULL
                 ORDER BY id LIMIT 1",
                params![run_id, number, origin.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(id) = id else {
            return Ok(None);
        };
        self.conn.execute(
            "UPDATE epic_decision SET answer = ?2, answered_at = ?3, answered_by = ?4
             WHERE id = ?1 AND answer IS NULL",
            params![id, DECISION_RESOLVED, now, DECISION_BY_ENGINE],
        )?;
        self.epic_decision(id)
    }

    /// Acrescenta à versão em vigor do plano a aresta manual `number`
    /// bloqueada por `blocker` (resposta "aguardar", #300) e grava a mesma
    /// correção manual no projeto, para os próximos planos.
    pub fn add_epic_plan_blocker(
        &self,
        run_id: i64,
        number: i64,
        blocker: i64,
        reason: &str,
        now: i64,
    ) -> Result<()> {
        if blocker <= 0 || blocker == number {
            return Err(LedgerError::Invalid(format!(
                "bloqueante inválido: {blocker}"
            )));
        }
        let run = self.require_epic_run(run_id)?;
        let Some(v) = run.plan_version else {
            return Err(LedgerError::Conflict(
                "a execução não tem plano aprovado".into(),
            ));
        };
        let tx = self.tx()?;
        self.conn.execute(
            "INSERT INTO epic_plan_edge (run_id, version, number, blocker, reason, source)
             VALUES (?1, ?2, ?3, ?4, ?5, 'manual')
             ON CONFLICT (run_id, version, number, blocker) DO UPDATE SET
               reason = excluded.reason, source = excluded.source",
            params![run_id, v, number, blocker, clip(reason, SHORT_MAX_CHARS)],
        )?;
        self.set_dependency_manual(
            run.project_id,
            number,
            blocker,
            crate::ManualEdit::Add,
            reason,
            now,
        )?;
        tx.commit()
    }

    /// A execução ativa e o nó cuja sessão é `session_id`.
    pub fn epic_node_by_session(&self, session_id: &str) -> Result<Option<(EpicRun, EpicNode)>> {
        let found: Option<(i64, i64)> = self
            .conn
            .query_row(
                &format!(
                    "SELECT n.run_id, n.number FROM epic_node n JOIN epic_run r ON r.id = n.run_id
                     WHERE n.session_id = ?1 AND r.{ACTIVE} ORDER BY n.run_id DESC LIMIT 1"
                ),
                [session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((run, n)) = found else {
            return Ok(None);
        };
        Ok(Some((
            self.require_epic_run(run)?,
            self.require_epic_node(run, n)?,
        )))
    }

    // --- nós -------------------------------------------------------------

    /// Os nós da execução, por número.
    pub fn epic_nodes(&self, run_id: i64) -> Result<Vec<EpicNode>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {NODE_COLS} FROM epic_node WHERE run_id = ?1 ORDER BY number"
        ))?;
        let rows = stmt.query_map([run_id], row_to_node)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn epic_node(&self, run_id: i64, number: i64) -> Result<Option<EpicNode>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {NODE_COLS} FROM epic_node WHERE run_id = ?1 AND number = ?2"),
                params![run_id, number],
                row_to_node,
            )
            .optional()?)
    }

    fn require_epic_node(&self, run_id: i64, number: i64) -> Result<EpicNode> {
        self.epic_node(run_id, number)?.ok_or_else(|| {
            LedgerError::NotFound("nó da execução", format!("#{number} da execução {run_id}"))
        })
    }

    /// Muda o estado do nó, recusando a transição inválida
    /// ([`EpicNodeState::can_transition`]). Entrar em `assumida` ou
    /// `estacionada` guarda o estado de onde veio (o de antes do
    /// estacionamento, se vier de `estacionada`); `assumida` grava
    /// `assumed_since`. `reason` substitui o motivo do nó.
    pub fn set_epic_node_state(
        &self,
        run_id: i64,
        number: i64,
        to: EpicNodeState,
        reason: Option<&str>,
        now: i64,
    ) -> Result<EpicNode> {
        let tx = self.tx()?;
        let node = self.require_epic_node(run_id, number)?;
        if !node.state.can_transition(to) {
            return Err(LedgerError::Conflict(format!(
                "transição inválida do nó #{number}: {} -> {to}",
                node.state
            )));
        }
        let parked =
            |s: EpicNodeState| matches!(s, EpicNodeState::Assumida | EpicNodeState::Estacionada);
        let prev = if parked(to) {
            if parked(node.state) {
                node.prev_state
            } else {
                Some(node.state)
            }
        } else {
            None
        };
        let assumed_since = match (to, node.state) {
            (EpicNodeState::Assumida, EpicNodeState::Assumida) => node.assumed_since,
            (EpicNodeState::Assumida, _) => Some(now),
            _ => None,
        };
        self.conn.execute(
            "UPDATE epic_node SET state = ?3, prev_state = ?4, assumed_since = ?5, reason = ?6,
                    updated_at = ?7
             WHERE run_id = ?1 AND number = ?2",
            params![
                run_id,
                number,
                to.as_str(),
                prev.map(|p| p.as_str()),
                assumed_since,
                reason.map(|r| clip(r, SHORT_MAX_CHARS)),
                now
            ],
        )?;
        tx.commit()?;
        self.require_epic_node(run_id, number)
    }

    /// Volta o nó `assumida` ou `estacionada` ao estado de antes
    /// ("devolver ao motor", retomada depois do estacionamento). Sem estado
    /// anterior de sessão: `em_pr` se o nó tem PR, senão `em_execucao`.
    pub fn restore_epic_node(&self, run_id: i64, number: i64, now: i64) -> Result<EpicNode> {
        let node = self.require_epic_node(run_id, number)?;
        if !matches!(
            node.state,
            EpicNodeState::Assumida | EpicNodeState::Estacionada
        ) {
            return Err(LedgerError::Conflict(format!(
                "o nó #{number} não está assumido nem estacionado ({})",
                node.state
            )));
        }
        let to = match node.prev_state {
            Some(s @ (EpicNodeState::EmExecucao | EpicNodeState::EmPr)) => s,
            _ if node.pr.is_some() => EpicNodeState::EmPr,
            _ => EpicNodeState::EmExecucao,
        };
        self.set_epic_node_state(run_id, number, to, None, now)
    }

    /// Muda os campos do nó além do estado ([`EpicNodePatch`]).
    pub fn update_epic_node(
        &self,
        run_id: i64,
        number: i64,
        p: &EpicNodePatch,
        now: i64,
    ) -> Result<EpicNode> {
        let tx = self.tx()?;
        let mut n = self.require_epic_node(run_id, number)?;
        if let Some(v) = &p.session_id {
            n.session_id = v.clone();
        }
        if let Some(v) = &p.worktree {
            n.worktree = v.clone();
        }
        if let Some(v) = p.pr {
            n.pr = v;
        }
        if let Some(v) = p.attempts {
            n.attempts = v;
        }
        if let Some(v) = &p.reason {
            n.reason = v.as_deref().map(|r| clip(r, SHORT_MAX_CHARS));
        }
        if let Some(v) = &p.rebase_head {
            n.rebase_head = v.clone();
        }
        if let Some(v) = p.rebase_at {
            n.rebase_at = v;
        }
        self.conn.execute(
            "UPDATE epic_node SET session_id = ?3, worktree = ?4, pr = ?5, attempts = ?6,
                    reason = ?7, rebase_head = ?8, rebase_at = ?9, updated_at = ?10
             WHERE run_id = ?1 AND number = ?2",
            params![
                run_id,
                number,
                n.session_id,
                n.worktree,
                n.pr,
                n.attempts,
                n.reason,
                n.rebase_head,
                n.rebase_at,
                now
            ],
        )?;
        tx.commit()?;
        self.require_epic_node(run_id, number)
    }

    /// A sessão de um nó como o motor a vê: estado e, ociosa, desde quando
    /// (o último `session_state` para `idle`, como no piloto); `None` = o
    /// hub ainda não a conhece.
    pub fn epic_session_info(&self, id: &str) -> Result<Option<EpicSessionInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT s.state,
                        coalesce((SELECT max(e.ts) FROM event e
                                  WHERE e.work_item_id = s.work_item_id AND e.session_id = s.id
                                    AND e.type = 'session_state'
                                    AND json_extract(e.payload, '$.to') = 'idle'),
                                 s.last_event_at),
                        s.cwd, s.last_event_at, s.started_at
                 FROM session s WHERE s.id = ?1",
                [id],
                |r| {
                    Ok(EpicSessionInfo {
                        state: enum_col(r, 0)?,
                        idle_since: r.get(1)?,
                        cwd: r.get(2)?,
                        last_event_at: r.get(3)?,
                        started_at: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// Última entrada humana (evento `human_input` do ambiente, #301) na
    /// sessão.
    pub fn last_human_input(&self, session_id: &str) -> Result<Option<i64>> {
        Ok(self.conn.query_row(
            "SELECT max(ts) FROM event WHERE session_id = ?1 AND type = 'human_input'",
            [session_id],
            |r| r.get(0),
        )?)
    }

    /// O último pedido do agente ao humano na sessão (evento `needs_human`
    /// do hook `Notification`: permissão, pergunta): hora e mensagem (#341).
    pub fn last_needs_human(&self, session_id: &str) -> Result<Option<(i64, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT ts, coalesce(json_extract(payload, '$.message'), '') FROM event
                 WHERE session_id = ?1 AND type = 'needs_human' ORDER BY ts DESC, id DESC LIMIT 1",
                [session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// A última vez que a sessão passou a `running` (evento `session_state`
    /// do ambiente): o agente pegou um texto e começou a trabalhar (#341).
    pub fn last_session_running(&self, session_id: &str) -> Result<Option<i64>> {
        Ok(self.conn.query_row(
            "SELECT max(ts) FROM event WHERE session_id = ?1 AND type = 'session_state'
               AND json_extract(payload, '$.to') = 'running'",
            [session_id],
            |r| r.get(0),
        )?)
    }

    /// Devolvida ao motor (#341): o pedido de merge já enviado é esquecido,
    /// para o motor pedir de novo (o anterior pode não ter chegado ao agente).
    /// As tentativas e o pedido de correção ficam.
    pub fn forget_close_merge(&self, work_item_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE autopilot_close SET merge_head = NULL WHERE work_item_id = ?1",
            [work_item_id],
        )?;
        Ok(())
    }

    /// O último evento `kind` do nó na execução (ms).
    /// O último evento `kind` da execução, de qualquer nó ou dela mesma
    /// (#396: o `wip_ready` da preparação).
    pub fn epic_run_event_at(&self, run_id: i64, kind: &str) -> Result<Option<i64>> {
        Ok(self.conn.query_row(
            "SELECT max(at) FROM epic_run_event WHERE run_id = ?1 AND kind = ?2",
            params![run_id, kind],
            |r| r.get(0),
        )?)
    }

    pub fn epic_node_event_at(&self, run_id: i64, number: i64, kind: &str) -> Result<Option<i64>> {
        Ok(self.conn.query_row(
            "SELECT max(at) FROM epic_run_event WHERE run_id = ?1 AND number = ?2 AND kind = ?3",
            params![run_id, number, kind],
            |r| r.get(0),
        )?)
    }

    // --- pedidos de decisão ---------------------------------------------

    /// Abre um pedido de decisão, com as opções da origem
    /// ([`EpicDecisionOrigin::options`]). Já há um pendente da mesma origem
    /// para o mesmo nó = devolve esse, sem duplicar.
    pub fn add_epic_decision(
        &self,
        run_id: i64,
        number: Option<i64>,
        origin: EpicDecisionOrigin,
        text: &str,
        now: i64,
    ) -> Result<EpicDecision> {
        let tx = self.tx()?;
        self.require_epic_run(run_id)?;
        let pending: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM epic_decision
                 WHERE run_id = ?1 AND number IS ?2 AND origin = ?3 AND answer IS NULL",
                params![run_id, number, origin.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        let id = match pending {
            Some(id) => id,
            None => {
                self.conn.execute(
                    "INSERT INTO epic_decision (run_id, number, origin, text, options,
                                                created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        run_id,
                        number,
                        origin.as_str(),
                        clip(text, LONG_MAX_CHARS),
                        serde_json::to_string(origin.options_for(number))
                            .unwrap_or_else(|_| "[]".into()),
                        now
                    ],
                )?;
                self.conn.last_insert_rowid()
            }
        };
        tx.commit()?;
        self.require_epic_decision(id)
    }

    pub fn epic_decision(&self, id: i64) -> Result<Option<EpicDecision>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {DECISION_COLS} FROM epic_decision WHERE id = ?1"),
                [id],
                row_to_decision,
            )
            .optional()?)
    }

    fn require_epic_decision(&self, id: i64) -> Result<EpicDecision> {
        self.epic_decision(id)?
            .ok_or_else(|| LedgerError::NotFound("pedido de decisão", id.to_string()))
    }

    /// Os pedidos da execução, do mais antigo para o mais novo; com
    /// `pending_only`, só os sem resposta.
    pub fn epic_decisions(&self, run_id: i64, pending_only: bool) -> Result<Vec<EpicDecision>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {DECISION_COLS} FROM epic_decision
             WHERE run_id = ?1 AND (NOT ?2 OR answer IS NULL) ORDER BY id"
        ))?;
        let rows = stmt.query_map(params![run_id, pending_only], row_to_decision)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Responde o pedido com uma das opções dele. Já respondido =
    /// `Conflict`.
    pub fn answer_epic_decision(
        &self,
        id: i64,
        answer: &str,
        by: &str,
        now: i64,
    ) -> Result<EpicDecision> {
        let tx = self.tx()?;
        let d = self.require_epic_decision(id)?;
        if d.answer.is_some() {
            return Err(LedgerError::Conflict(format!(
                "o pedido {id} já foi respondido"
            )));
        }
        if !d.options.iter().any(|o| o == answer) {
            return Err(LedgerError::Invalid(format!(
                "resposta inválida: {answer} (aceitas: {})",
                d.options.join(", ")
            )));
        }
        self.conn.execute(
            "UPDATE epic_decision SET answer = ?2, answered_at = ?3, answered_by = ?4
             WHERE id = ?1",
            params![id, answer, now, by],
        )?;
        tx.commit()?;
        self.require_epic_decision(id)
    }

    /// Encerra os pedidos sem resposta das sub-issues já mescladas na `wip`
    /// (#341): o merge resolve o que eles pediam (CI esgotado, sem
    /// progresso, conflito de rebase...), e nenhuma opção deles serve mais.
    /// Resposta [`DECISION_RESOLVED`], por [`DECISION_BY_ENGINE`]. Devolve os
    /// pedidos encerrados.
    pub fn resolve_merged_epic_decisions(
        &self,
        run_id: i64,
        now: i64,
    ) -> Result<Vec<EpicDecision>> {
        let tx = self.tx()?;
        let ids: Vec<i64> = {
            let mut stmt = self.conn.prepare(
                "SELECT d.id FROM epic_decision d
                 JOIN epic_node n ON n.run_id = d.run_id AND n.number = d.number
                 WHERE d.run_id = ?1 AND d.answer IS NULL AND n.state = ?2
                 ORDER BY d.id",
            )?;
            let rows = stmt.query_map(params![run_id, EpicNodeState::Mesclada.as_str()], |r| {
                r.get(0)
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in &ids {
            self.conn.execute(
                "UPDATE epic_decision SET answer = ?2, answered_at = ?3, answered_by = ?4
                 WHERE id = ?1 AND answer IS NULL",
                params![id, DECISION_RESOLVED, now, DECISION_BY_ENGINE],
            )?;
        }
        tx.commit()?;
        ids.into_iter()
            .map(|id| self.require_epic_decision(id))
            .collect()
    }

    // --- eventos ---------------------------------------------------------

    /// Grava um evento do motor; devolve o id.
    pub fn add_epic_run_event(&self, e: &EpicRunEvent) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO epic_run_event (run_id, at, kind, number, reason, message)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![e.run_id, e.at, e.kind, e.number, e.reason, e.message],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Os últimos `n` eventos da execução, do mais antigo ao mais novo.
    pub fn epic_run_events_tail(&self, run_id: i64, n: usize) -> Result<Vec<EpicRunEvent>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, run_id, at, kind, number, reason, message FROM epic_run_event
             WHERE run_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![run_id, n as i64], |r| {
            Ok(EpicRunEvent {
                id: r.get(0)?,
                run_id: r.get(1)?,
                at: r.get(2)?,
                kind: r.get(3)?,
                number: r.get(4)?,
                reason: r.get(5)?,
                message: r.get(6)?,
            })
        })?;
        let mut v: Vec<EpicRunEvent> = rows.collect::<rusqlite::Result<_>>()?;
        v.reverse();
        Ok(v)
    }

    /// Eventos da execução depois do id `after` (0 = desde o início), em
    /// ordem, até `limit`.
    pub fn epic_run_events(
        &self,
        run_id: i64,
        after: i64,
        limit: usize,
    ) -> Result<Vec<EpicRunEvent>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, run_id, at, kind, number, reason, message FROM epic_run_event
             WHERE run_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![run_id, after, limit as i64], |r| {
            Ok(EpicRunEvent {
                id: r.get(0)?,
                run_id: r.get(1)?,
                at: r.get(2)?,
                kind: r.get(3)?,
                number: r.get(4)?,
                reason: r.get(5)?,
                message: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // --- log do motor (#395) ---------------------------------------------

    /// Anota um aviso ou erro do ciclo da execução. A mesma mensagem da
    /// linha ativa mais recente do nível só soma `count` e move `last_at`;
    /// outra resolve as ativas do nível e abre uma linha nova. Devolve
    /// `true` quando abriu linha nova (a mensagem mudou).
    pub fn note_epic_run_log(
        &self,
        run_id: i64,
        level: EpicRunLogLevel,
        message: &str,
        now: i64,
    ) -> Result<bool> {
        let message = clip(message, LONG_MAX_CHARS);
        let tx = self.tx()?;
        let last: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT id, message FROM epic_run_log
                 WHERE run_id = ?1 AND level = ?2 AND resolved_at IS NULL
                 ORDER BY id DESC LIMIT 1",
                params![run_id, level.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let new = match last {
            Some((id, m)) if m == message => {
                self.conn.execute(
                    "UPDATE epic_run_log SET count = count + 1, last_at = ?2 WHERE id = ?1",
                    params![id, now],
                )?;
                false
            }
            _ => {
                self.conn.execute(
                    "UPDATE epic_run_log SET resolved_at = ?3
                     WHERE run_id = ?1 AND level = ?2 AND resolved_at IS NULL",
                    params![run_id, level.as_str(), now],
                )?;
                self.conn.execute(
                    "INSERT INTO epic_run_log (run_id, level, message, first_at, last_at)
                     VALUES (?1, ?2, ?3, ?4, ?4)",
                    params![run_id, level.as_str(), message, now],
                )?;
                true
            }
        };
        tx.commit()?;
        Ok(new)
    }

    /// O ciclo da execução voltou a passar: resolve as linhas ativas do log.
    /// Devolve `true` se havia erro ativo.
    pub fn resolve_epic_run_log(&self, run_id: i64, now: i64) -> Result<bool> {
        let had_error = self.epic_run_cycle_error(run_id)?.is_some();
        self.conn.execute(
            "UPDATE epic_run_log SET resolved_at = ?2 WHERE run_id = ?1 AND resolved_at IS NULL",
            params![run_id, now],
        )?;
        Ok(had_error)
    }

    /// O erro ativo do ciclo da execução (o mais recente); `None` = o ciclo
    /// passa.
    pub fn epic_run_cycle_error(&self, run_id: i64) -> Result<Option<EpicRunLog>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {LOG_COLS} FROM epic_run_log
                     WHERE run_id = ?1 AND level = 'erro' AND resolved_at IS NULL
                     ORDER BY id DESC LIMIT 1"
                ),
                params![run_id],
                row_to_log,
            )
            .optional()?)
    }

    /// As `n` linhas mais recentes do log da execução, da mais nova à mais
    /// antiga.
    pub fn epic_run_log(&self, run_id: i64, n: usize) -> Result<Vec<EpicRunLog>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {LOG_COLS} FROM epic_run_log WHERE run_id = ?1 ORDER BY id DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![run_id, n as i64], row_to_log)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ManualEdit, NewHubProject};

    fn hub() -> (Hub, i64) {
        let hub = Hub::open_in_memory().unwrap();
        let p = hub
            .add_project(&NewHubProject {
                owner: "acme".into(),
                repo: "acme-web".into(),
                name: "acme-web".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap();
        (hub, p.project.id)
    }

    fn new_run(pid: i64, epic: i64, env: &str) -> NewEpicRun {
        NewEpicRun {
            project_id: pid,
            epic,
            env_id: env.into(),
            started_by: "fulano".into(),
            max_parallel: None,
            plan_model: None,
            plan_effort: None,
        }
    }

    fn node(n: i64, model: &str, areas: &[&str]) -> EpicPlanNodeInput {
        EpicPlanNodeInput {
            number: n,
            model: Some(model.into()),
            effort: None,
            areas: areas.iter().map(|a| a.to_string()).collect(),
            reason: format!("motivo da #{n}"),
        }
    }

    fn draft(nodes: Vec<EpicPlanNodeInput>) -> EpicPlanDraft {
        EpicPlanDraft {
            nodes,
            summary: "plano".into(),
            proposals: vec![],
            session_id: Some("s-plano".into()),
        }
    }

    /// Proposta completa (#444), sem bloqueantes.
    fn proposal(kind: &str, title: &str, from: Option<i64>, position: i64) -> EpicProposal {
        EpicProposal {
            kind: kind.into(),
            title: title.into(),
            from,
            model: Some("sonnet".into()),
            areas: vec![format!("docs/{position}/")],
            position: Some(position),
            reason: format!("motivo de {title}"),
            ..Default::default()
        }
    }

    fn by_number(n: i64) -> EpicProposalBlocker {
        EpicProposalBlocker {
            number: Some(n),
            reason: format!("depois da #{n}"),
            ..Default::default()
        }
    }

    fn by_proposal(i: u32) -> EpicProposalBlocker {
        EpicProposalBlocker {
            proposal: Some(i),
            reason: format!("depois da proposta {i}"),
            ..Default::default()
        }
    }

    fn edges_of(plan: &EpicPlan) -> Vec<(i64, i64)> {
        plan.edges.iter().map(|e| (e.number, e.blocker)).collect()
    }

    fn numbers_of(plan: &EpicPlan) -> Vec<i64> {
        plan.nodes.iter().map(|n| n.number).collect()
    }

    fn approval(version: i64) -> EpicApproval {
        EpicApproval {
            version,
            approved_by: "fulano".into(),
            max_parallel: 3,
            code_review: true,
            fingerprints: [(11, "f11".to_string())].into(),
        }
    }

    /// Execução já aprovada com as sub-issues 11 e 12 (12 bloqueada pela 11).
    fn running(hub: &Hub, pid: i64) -> EpicRun {
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        hub.set_dependency_manual(pid, 12, 11, ManualEdit::Add, "precisa da 11", 1)
            .unwrap();
        hub.save_epic_plan_draft(
            run.id,
            &draft(vec![
                node(11, "opus", &["crates/a/"]),
                node(12, "haiku", &[]),
            ]),
            2,
        )
        .unwrap();
        hub.approve_epic_plan(run.id, &approval(1), 3).unwrap()
    }

    /// #396: a execução nasce com o piso do PR de integração: o maior PR do
    /// épico já fechado ou mesclado. PR aberto e PR de outro item não contam.
    #[test]
    fn piso_do_pr_de_integracao_na_criacao() {
        let (hub, pid) = hub();
        let r = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        assert_eq!(r.integration_pr_floor, None);
        hub.set_epic_run_status(r.id, EpicRunStatus::Cancelado, None, None, 2)
            .unwrap();
        hub.conn
            .execute_batch(&format!(
                "INSERT INTO work_item (project_id, gh_number, kind, status, branch, created_at)
                   VALUES ({pid}, 10, 'epic', 'em_execucao', 'wip/10-x', 1),
                          ({pid}, 11, 'issue', 'em_execucao', 'feat/11', 1);
                 INSERT INTO pr_cache (project_id, number, work_item_id, head, base, state, url,
                                       updated_at, synced_at)
                   SELECT {pid}, n, w.id, h, b, s, '', 1, 1
                     FROM (SELECT 20 AS n, 10 AS g, 'wip/10-x' AS h, 'develop' AS b,
                                  'merged' AS s
                           UNION ALL SELECT 22, 10, 'wip/10-x', 'develop', 'closed'
                           UNION ALL SELECT 25, 10, 'wip/10-x', 'develop', 'open'
                           UNION ALL SELECT 30, 11, 'feat/11', 'wip/10-x', 'merged') x
                     JOIN work_item w ON w.project_id = {pid} AND w.gh_number = x.g;"
            ))
            .unwrap();
        let r = hub.create_epic_run(&new_run(pid, 10, "env-a"), 3).unwrap();
        assert_eq!(r.integration_pr_floor, Some(22));
        let r = hub.epic_run(r.id).unwrap().unwrap();
        assert_eq!(r.integration_pr_floor, Some(22));
    }

    #[test]
    fn cria_execucao_em_planejando_uma_ativa_por_epico() {
        let (hub, pid) = hub();
        let r = hub.create_epic_run(&new_run(pid, 10, "env-a"), 5).unwrap();
        assert_eq!(r.status, EpicRunStatus::Planejando);
        assert_eq!((r.owner.as_str(), r.epic, r.max_parallel), ("acme", 10, 2));
        assert_eq!((r.plan_version, r.plan_session.as_deref()), (None, None));
        let r = hub
            .set_epic_run_plan_session(r.id, Some("s-plano"), 5)
            .unwrap();
        assert_eq!(r.plan_session.as_deref(), Some("s-plano"));
        let r = hub
            .set_epic_run_integration_session(r.id, Some("s-int"), 6)
            .unwrap();
        assert_eq!(r.integration_session.as_deref(), Some("s-int"));
        // Outra para o mesmo épico: recusada.
        assert!(matches!(
            hub.create_epic_run(&new_run(pid, 10, "env-b"), 6),
            Err(LedgerError::Conflict(_))
        ));
        // Outro épico no mesmo ambiente: aceita.
        hub.create_epic_run(&new_run(pid, 20, "env-a"), 6).unwrap();
        assert_eq!(hub.active_epic_runs().unwrap().len(), 2);
        // Cancelada, o épico aceita outra.
        hub.set_epic_run_status(r.id, EpicRunStatus::Cancelado, None, None, 7)
            .unwrap();
        let again = hub.create_epic_run(&new_run(pid, 10, "env-a"), 8).unwrap();
        assert_eq!(hub.active_epic_run(pid, 10).unwrap().unwrap().id, again.id);
        assert_eq!(hub.epic_runs(pid, 10).unwrap().len(), 2);
        let cancelled = hub.epic_run(r.id).unwrap().unwrap();
        assert_eq!(cancelled.ended_at, Some(7));
    }

    #[test]
    fn criacao_recusa_dados_invalidos() {
        let (hub, pid) = hub();
        let mut n = new_run(pid, 10, "env-a");
        n.max_parallel = Some(0);
        assert!(hub.create_epic_run(&n, 1).is_err());
        n.max_parallel = Some(EPIC_RUN_PARALLEL_CEILING + 1);
        assert!(hub.create_epic_run(&n, 1).is_err());
        assert!(hub.create_epic_run(&new_run(pid, 0, "env-a"), 1).is_err());
        assert!(hub.create_epic_run(&new_run(pid, 10, " "), 1).is_err());
        assert!(matches!(
            hub.create_epic_run(&new_run(pid + 99, 10, "env-a"), 1),
            Err(LedgerError::NotFound(..))
        ));
    }

    #[test]
    fn rascunho_vai_para_aguardando_aprovacao_com_todos_os_campos() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        hub.set_dependency_manual(pid, 12, 11, ManualEdit::Add, "precisa da 11", 1)
            .unwrap();
        // Aresta de outra issue fora do plano não entra.
        hub.set_dependency_manual(pid, 99, 11, ManualEdit::Add, "", 1)
            .unwrap();
        let mut d = draft(vec![
            node(12, "haiku", &["./ui/src/", "ui/src/"]),
            node(11, "opus", &["crates/a/**"]),
        ]);
        d.nodes[1].effort = Some("high".into());
        d.proposals = vec![proposal("nova", "Faltou a migração", None, 2)];
        let plan = hub.save_epic_plan_draft(run.id, &d, 2).unwrap();
        assert_eq!((plan.version, plan.state), (1, EpicPlanState::Rascunho));
        assert_eq!(plan.session_id.as_deref(), Some("s-plano"));
        assert_eq!(plan.proposals.len(), 1);
        let nodes: Vec<_> = plan
            .nodes
            .iter()
            .map(|n| (n.number, n.position, n.areas.clone()))
            .collect();
        assert_eq!(
            nodes,
            vec![
                (12, 0, vec!["ui/src/".to_string()]),
                (11, 1, vec!["crates/a/**".to_string()])
            ]
        );
        assert_eq!(plan.nodes[1].effort.as_deref(), Some("high"));
        assert_eq!(
            plan.edges
                .iter()
                .map(|e| (e.number, e.blocker))
                .collect::<Vec<_>>(),
            vec![(12, 11)]
        );
        let r = hub.epic_run(run.id).unwrap().unwrap();
        assert_eq!(r.status, EpicRunStatus::AguardandoAprovacao);
        // Regravar com o rascunho já em aprovação (#442): versão nova, e a
        // anterior fica substituída; aprovar a versão vista é recusado.
        let again = hub
            .save_epic_plan_draft(run.id, &draft(vec![node(11, "opus", &[])]), 3)
            .unwrap();
        assert_eq!((again.version, again.nodes.len()), (2, 1));
        assert_eq!(again.state, EpicPlanState::Rascunho);
        assert_eq!(
            hub.epic_plan(run.id, 1).unwrap().unwrap().state,
            EpicPlanState::Substituido
        );
        assert_eq!(hub.latest_epic_plan(run.id).unwrap().unwrap().version, 2);
        let r = hub.epic_run(run.id).unwrap().unwrap();
        assert_eq!(r.status, EpicRunStatus::AguardandoAprovacao);
        assert!(matches!(
            hub.approve_epic_plan(run.id, &approval(1), 4),
            Err(LedgerError::Conflict(_))
        ));
        assert_eq!(
            hub.approve_epic_plan(run.id, &approval(2), 4)
                .unwrap()
                .plan_version,
            Some(2)
        );
    }

    #[test]
    fn rascunho_invalido_e_recusado() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        let bad = [
            draft(vec![]),
            draft(vec![node(11, "opus", &[]), node(11, "opus", &[])]),
            draft(vec![node(10, "opus", &[])]),
            draft(vec![node(-1, "opus", &[])]),
            draft(vec![node(11, "gpt", &[])]),
            draft(vec![node(11, "opus", &["/etc"])]),
            {
                let mut d = draft(vec![node(11, "opus", &[])]);
                d.proposals = vec![proposal("dividir", "Parte", None, 0)];
                d
            },
        ];
        for d in &bad {
            assert!(
                matches!(
                    hub.save_epic_plan_draft(run.id, d, 2),
                    Err(LedgerError::Invalid(_))
                ),
                "{d:?}"
            );
        }
        assert_eq!(hub.latest_epic_plan(run.id).unwrap(), None);
    }

    #[test]
    fn aprovacao_congela_versao_e_cria_os_nos() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        assert_eq!(run.status, EpicRunStatus::Executando);
        assert_eq!(
            (run.plan_version, run.max_parallel, run.code_review),
            (Some(1), 3, true)
        );
        let nodes: Vec<_> = hub
            .epic_nodes(run.id)
            .unwrap()
            .into_iter()
            .map(|n| (n.number, n.state))
            .collect();
        assert_eq!(
            nodes,
            vec![(11, EpicNodeState::Pendente), (12, EpicNodeState::Pendente)]
        );
        // Mudar a aresta depois não muda a versão aprovada.
        hub.set_dependency_manual(pid, 12, 11, ManualEdit::Remove, "", 9)
            .unwrap();
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        assert_eq!(plan.state, EpicPlanState::Aprovado);
        assert_eq!(plan.approved_by.as_deref(), Some("fulano"));
        assert_eq!(plan.edges.len(), 1);
        assert_eq!(plan.edges[0].source, "manual");
        // Impressão digital congelada (a 12 não tinha).
        assert_eq!(plan.nodes[0].fingerprint.as_deref(), Some("f11"));
        assert_eq!(plan.nodes[1].fingerprint, None);
        hub.set_epic_plan_fingerprint(run.id, 12, "f12").unwrap();
        assert!(hub.set_epic_plan_fingerprint(run.id, 99, "x").is_err());
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        assert_eq!(plan.nodes[1].fingerprint.as_deref(), Some("f12"));
    }

    #[test]
    fn modelo_do_no_muda_so_no_rascunho() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        let mut d = draft(vec![node(11, "opus", &[])]);
        d.nodes[0].model = None;
        hub.save_epic_plan_draft(run.id, &d, 2).unwrap();
        let agent = |m: &str, e: Option<&str>| IssueAgent {
            model: Some(m.into()),
            effort: e.map(String::from),
        };
        assert!(hub
            .set_epic_plan_node_agent(run.id, 11, &agent("gpt", None))
            .is_err());
        assert!(hub
            .set_epic_plan_node_agent(run.id, 99, &agent("haiku", None))
            .is_err());
        let p = hub
            .set_epic_plan_node_agent(run.id, 11, &agent("haiku", Some("low")))
            .unwrap();
        assert_eq!(
            (p.nodes[0].model.as_deref(), p.nodes[0].effort.as_deref()),
            (Some("haiku"), Some("low"))
        );
        hub.approve_epic_plan(run.id, &approval(1), 3).unwrap();
        assert!(hub
            .set_epic_plan_node_agent(run.id, 11, &agent("opus", None))
            .is_err());
    }

    /// #395: a sub-issue com PR mesclado na `wip` fora do motor nasce
    /// `mesclada` na aprovação, com o PR; a mesclada em outra base, não.
    #[test]
    fn aprovacao_com_sub_issue_ja_mesclada_na_wip() {
        let (hub, pid) = hub();
        let epic = hub.ensure_work_item("acme", "acme-web", 10).unwrap();
        hub.conn()
            .execute(
                "UPDATE work_item SET branch = 'wip/10-x' WHERE id = ?1",
                params![epic],
            )
            .unwrap();
        let w11 = hub.ensure_work_item("acme", "acme-web", 11).unwrap();
        let w12 = hub.ensure_work_item("acme", "acme-web", 12).unwrap();
        let pr = |n: i64, wi: i64, base: &str| crate::PrRow {
            number: n,
            work_item_id: wi,
            head: format!("feat/{n}"),
            base: base.into(),
            state: ct_core::PrState::Merged,
            url: String::new(),
            updated_at: n,
            head_sha: None,
        };
        hub.apply_github(
            &crate::GithubSnapshot {
                project_id: pid,
                prs: vec![pr(13, w11, "wip/10-x"), pr(14, w12, "develop")],
                synced_at: 1,
                ..Default::default()
            },
            "env-a",
        )
        .unwrap();
        let run = running(&hub, pid);
        let n11 = hub.epic_node(run.id, 11).unwrap().unwrap();
        assert_eq!((n11.state, n11.pr), (EpicNodeState::Mesclada, Some(13)));
        let n12 = hub.epic_node(run.id, 12).unwrap().unwrap();
        assert_eq!((n12.state, n12.pr), (EpicNodeState::Pendente, None));
    }

    /// #395: o merge na `wip` é fato, de qualquer estado do nó.
    #[test]
    fn no_pendente_vai_direto_para_mesclada() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        let n = hub
            .set_epic_node_state(run.id, 12, EpicNodeState::Mesclada, None, 4)
            .unwrap();
        assert_eq!(n.state, EpicNodeState::Mesclada);
    }

    /// #395: a mesma mensagem soma; outra abre linha nova; o ciclo que volta
    /// a passar resolve.
    #[test]
    fn log_do_motor_soma_repeticoes_e_resolve() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        let erro = EpicRunLogLevel::Erro;
        assert!(!hub.resolve_epic_run_log(run.id, 4).unwrap());
        assert!(hub.note_epic_run_log(run.id, erro, "falhou A", 5).unwrap());
        assert!(!hub.note_epic_run_log(run.id, erro, "falhou A", 6).unwrap());
        assert!(!hub.note_epic_run_log(run.id, erro, "falhou A", 7).unwrap());
        let e = hub.epic_run_cycle_error(run.id).unwrap().unwrap();
        assert_eq!(
            (e.message.as_str(), e.first_at, e.last_at, e.count),
            ("falhou A", 5, 7, 3)
        );
        assert!(hub.note_epic_run_log(run.id, erro, "falhou B", 8).unwrap());
        let log = hub.epic_run_log(run.id, 10).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(
            (log[0].message.as_str(), log[0].resolved_at),
            ("falhou B", None)
        );
        assert_eq!(
            (log[1].message.as_str(), log[1].resolved_at),
            ("falhou A", Some(8))
        );
        assert!(hub.resolve_epic_run_log(run.id, 9).unwrap());
        assert!(hub.epic_run_cycle_error(run.id).unwrap().is_none());
        assert!(!hub.resolve_epic_run_log(run.id, 10).unwrap());
        // O mesmo erro depois de resolvido abre linha nova.
        assert!(hub.note_epic_run_log(run.id, erro, "falhou B", 11).unwrap());
        assert_eq!(hub.epic_run_log(run.id, 10).unwrap().len(), 3);
    }

    #[test]
    fn aprovacao_recusa_versao_velha_e_no_sem_modelo() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        // Sem plano.
        assert!(hub.approve_epic_plan(run.id, &approval(1), 2).is_err());
        let mut d = draft(vec![node(11, "opus", &[])]);
        d.nodes[0].model = None;
        hub.save_epic_plan_draft(run.id, &d, 2).unwrap();
        assert!(matches!(
            hub.approve_epic_plan(run.id, &approval(1), 3),
            Err(LedgerError::Conflict(_))
        ));
        // Regravado em aprovação: a v2 (#442); a v1 e a v3 são recusadas.
        hub.save_epic_plan_draft(run.id, &draft(vec![node(11, "opus", &[])]), 4)
            .unwrap();
        assert!(hub.approve_epic_plan(run.id, &approval(1), 5).is_err());
        assert!(hub.approve_epic_plan(run.id, &approval(3), 5).is_err());
        let mut a = approval(2);
        a.max_parallel = 0;
        assert!(hub.approve_epic_plan(run.id, &a, 5).is_err());
        hub.approve_epic_plan(run.id, &approval(2), 5).unwrap();
        // Aprovada, não aprova de novo.
        assert!(hub.approve_epic_plan(run.id, &approval(2), 6).is_err());
    }

    #[test]
    fn replanejamento_cria_versao_nova_e_preserva_nos_mesclados() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        for to in [
            EpicNodeState::Pronta,
            EpicNodeState::EmExecucao,
            EpicNodeState::EmPr,
            EpicNodeState::Mesclada,
        ] {
            hub.set_epic_node_state(run.id, 11, to, None, 4).unwrap();
        }
        hub.set_epic_run_status(run.id, EpicRunStatus::Replanejando, None, None, 5)
            .unwrap();
        // v2: a 12 sai do plano (não começou), entra a 13.
        let plan = hub
            .save_epic_plan_draft(
                run.id,
                &draft(vec![node(11, "opus", &[]), node(13, "sonnet", &[])]),
                6,
            )
            .unwrap();
        assert_eq!(plan.version, 2);
        let r = hub.approve_epic_plan(run.id, &approval(2), 7).unwrap();
        assert_eq!(r.plan_version, Some(2));
        let nodes: Vec<_> = hub
            .epic_nodes(run.id)
            .unwrap()
            .into_iter()
            .map(|n| (n.number, n.state))
            .collect();
        assert_eq!(
            nodes,
            vec![(11, EpicNodeState::Mesclada), (13, EpicNodeState::Pendente)]
        );
        assert_eq!(
            hub.epic_plan(run.id, 1).unwrap().unwrap().state,
            EpicPlanState::Substituido
        );
        assert_eq!(
            hub.latest_epic_plan(run.id).unwrap().unwrap().state,
            EpicPlanState::Aprovado
        );
    }

    #[test]
    fn transicoes_invalidas_da_execucao_sao_recusadas() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        for to in [
            EpicRunStatus::Executando,
            EpicRunStatus::Integrando,
            EpicRunStatus::Pausado,
            EpicRunStatus::Concluido,
        ] {
            assert!(matches!(
                hub.set_epic_run_status(run.id, to, None, None, 2),
                Err(LedgerError::Conflict(_))
            ));
        }
        // Aprovar não vale sem passar por aguardando_aprovacao.
        assert!(hub.approve_epic_plan(run.id, &approval(1), 2).is_err());
        assert_eq!(
            hub.epic_run(run.id).unwrap().unwrap().status,
            EpicRunStatus::Planejando
        );
    }

    #[test]
    fn pausa_e_estacionamento_guardam_motivo_e_retomada() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        // Estacionar sem resume_at: recusado.
        assert!(hub
            .set_epic_run_status(run.id, EpicRunStatus::Estacionado, None, None, 4)
            .is_err());
        let r = hub
            .set_epic_run_status(
                run.id,
                EpicRunStatus::Estacionado,
                Some("five_hour"),
                Some(1_000),
                4,
            )
            .unwrap();
        assert_eq!(
            (r.status, r.paused_reason.as_deref(), r.resume_at),
            (EpicRunStatus::Estacionado, Some("five_hour"), Some(1_000))
        );
        let r = hub.set_epic_run_resume_at(run.id, 2_000, 4).unwrap();
        assert_eq!(r.resume_at, Some(2_000));
        // Pausa manual sobre o estacionamento: some o resume_at.
        let r = hub
            .set_epic_run_status(run.id, EpicRunStatus::Pausado, Some("almoço"), Some(9), 5)
            .unwrap();
        assert_eq!(
            (r.paused_reason.as_deref(), r.resume_at),
            (Some("almoço"), None)
        );
        // Só a estacionada reagenda.
        assert!(hub.set_epic_run_resume_at(run.id, 2_000, 5).is_err());
        // Pausado não estaciona.
        assert!(hub
            .set_epic_run_status(run.id, EpicRunStatus::Estacionado, None, Some(9), 6)
            .is_err());
        let r = hub
            .set_epic_run_status(run.id, EpicRunStatus::Executando, None, None, 6)
            .unwrap();
        assert_eq!(
            (r.paused_reason, r.resume_at, r.ended_at),
            (None, None, None)
        );
        let r = hub.set_epic_run_parallel(run.id, 5, 7).unwrap();
        assert_eq!(r.max_parallel, 5);
        assert!(hub.set_epic_run_parallel(run.id, 9, 7).is_err());
        hub.set_epic_run_status(run.id, EpicRunStatus::Cancelado, None, None, 8)
            .unwrap();
        assert!(hub.set_epic_run_parallel(run.id, 2, 9).is_err());
        assert!(hub
            .set_epic_run_status(run.id, EpicRunStatus::Executando, None, None, 9)
            .is_err());
    }

    #[test]
    fn transicoes_invalidas_do_no_sao_recusadas() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        assert!(matches!(
            hub.set_epic_node_state(run.id, 11, EpicNodeState::EmPr, None, 4),
            Err(LedgerError::Conflict(_))
        ));
        assert!(matches!(
            hub.set_epic_node_state(run.id, 99, EpicNodeState::Pronta, None, 4),
            Err(LedgerError::NotFound(..))
        ));
        for to in [
            EpicNodeState::Pronta,
            EpicNodeState::EmExecucao,
            EpicNodeState::Mesclada,
        ] {
            hub.set_epic_node_state(run.id, 11, to, None, 4).unwrap();
        }
        assert!(hub
            .set_epic_node_state(run.id, 11, EpicNodeState::EmExecucao, None, 5)
            .is_err());
    }

    #[test]
    fn assumida_e_devolvida_volta_ao_estado_anterior() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        for to in [
            EpicNodeState::Pronta,
            EpicNodeState::EmExecucao,
            EpicNodeState::EmPr,
        ] {
            hub.set_epic_node_state(run.id, 11, to, None, 4).unwrap();
        }
        hub.update_epic_node(
            run.id,
            11,
            &EpicNodePatch {
                session_id: Some(Some("s-11".into())),
                worktree: Some(Some("wt/11".into())),
                pr: Some(Some(31)),
                attempts: Some(2),
                rebase_head: Some(Some("abc".into())),
                ..Default::default()
            },
            4,
        )
        .unwrap();
        // Estacionada e depois assumida: guarda o em_pr de antes.
        hub.set_epic_node_state(run.id, 11, EpicNodeState::Estacionada, None, 5)
            .unwrap();
        let n = hub
            .set_epic_node_state(run.id, 11, EpicNodeState::Assumida, None, 6)
            .unwrap();
        assert_eq!(
            (n.state, n.prev_state, n.assumed_since),
            (EpicNodeState::Assumida, Some(EpicNodeState::EmPr), Some(6))
        );
        assert_eq!(
            (n.session_id.as_deref(), n.pr, n.attempts),
            (Some("s-11"), Some(31), 2)
        );
        assert_eq!((n.rebase_head.as_deref(), n.rebase_at), (Some("abc"), None));
        let n = hub.restore_epic_node(run.id, 11, 7).unwrap();
        assert_eq!(
            (n.state, n.prev_state, n.assumed_since),
            (EpicNodeState::EmPr, None, None)
        );
        assert!(hub.restore_epic_node(run.id, 11, 8).is_err());
        // Limpar campos.
        let n = hub
            .update_epic_node(
                run.id,
                11,
                &EpicNodePatch {
                    worktree: Some(None),
                    reason: Some(Some("mudança não commitada".into())),
                    ..Default::default()
                },
                9,
            )
            .unwrap();
        assert_eq!(
            (n.worktree, n.reason.as_deref()),
            (None, Some("mudança não commitada"))
        );
    }

    #[test]
    fn pedidos_de_decisao_sem_duplicar_e_com_resposta_valida() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        let d = hub
            .add_epic_decision(
                run.id,
                Some(11),
                EpicDecisionOrigin::CiEsgotado,
                "CI falhou 3x",
                4,
            )
            .unwrap();
        assert_eq!(d.options, vec!["assumir", "mais_tentativas", "replanejar"]);
        let same = hub
            .add_epic_decision(
                run.id,
                Some(11),
                EpicDecisionOrigin::CiEsgotado,
                "de novo",
                5,
            )
            .unwrap();
        assert_eq!(same.id, d.id);
        hub.add_epic_decision(run.id, None, EpicDecisionOrigin::IssueAlterada, "mudou", 5)
            .unwrap();
        assert_eq!(hub.epic_decisions(run.id, true).unwrap().len(), 2);
        assert!(matches!(
            hub.answer_epic_decision(d.id, "talvez", "fulano", 6),
            Err(LedgerError::Invalid(_))
        ));
        let a = hub
            .answer_epic_decision(d.id, "mais_tentativas", "fulano", 6)
            .unwrap();
        assert_eq!(
            (a.answer.as_deref(), a.answered_at, a.answered_by.as_deref()),
            (Some("mais_tentativas"), Some(6), Some("fulano"))
        );
        assert!(hub
            .answer_epic_decision(d.id, "assumir", "fulano", 7)
            .is_err());
        assert_eq!(hub.epic_decisions(run.id, true).unwrap().len(), 1);
        assert_eq!(hub.epic_decisions(run.id, false).unwrap().len(), 2);
        // Respondido, a mesma situação abre um pedido novo.
        let novo = hub
            .add_epic_decision(run.id, Some(11), EpicDecisionOrigin::CiEsgotado, "", 8)
            .unwrap();
        assert_ne!(novo.id, d.id);
    }

    #[test]
    fn eventos_em_ordem_depois_do_id() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        for (i, k) in ["started", "merged", "worktree_removed"].iter().enumerate() {
            hub.add_epic_run_event(&EpicRunEvent {
                run_id: run.id,
                at: i as i64,
                kind: k.to_string(),
                number: Some(11),
                message: format!("evento {k}"),
                ..Default::default()
            })
            .unwrap();
        }
        let all = hub.epic_run_events(run.id, 0, 100).unwrap();
        assert_eq!(all.len(), 3);
        let after = hub.epic_run_events(run.id, all[0].id, 1).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].kind, "merged");
    }

    /// Migração 46 num `hub.db` da 45: o projeto e as arestas do piloto
    /// ficam, e o épico do projeto aceita uma execução com plano.
    /// #341: a migração 49 fecha os pedidos pendentes que ficaram em
    /// execuções já encerradas antes da correção.
    #[test]
    fn migracao_49_fecha_pedidos_de_execucoes_encerradas() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("hub.db");
        let (ativa, encerrada) = {
            let hub = Hub::open(&db).unwrap();
            let pid = hub
                .add_project(&crate::NewHubProject {
                    owner: "acme".into(),
                    repo: "acme-web".into(),
                    name: "acme-web".into(),
                    base_branch: "develop".into(),
                    protected_branches: vec![],
                })
                .unwrap()
                .project
                .id;
            let a = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
            let e = hub.create_epic_run(&new_run(pid, 20, "env-a"), 1).unwrap();
            for r in [&a, &e] {
                hub.add_epic_decision(r.id, None, EpicDecisionOrigin::PlanoFalhou, "x", 2)
                    .unwrap();
            }
            // Como antes da correção: cancelada, com o pedido ainda pendente.
            hub.conn
                .execute_batch(&format!(
                    "UPDATE epic_run SET status = 'cancelado', ended_at = 5 WHERE id = {};
                     UPDATE epic_decision SET answer = NULL, answered_by = NULL, answered_at = NULL;
                     DROP TABLE project_release;
                     DROP TABLE project_delivery;
                     ALTER TABLE env DROP COLUMN resources;
                     ALTER TABLE env DROP COLUMN resources_reported_at;
                     DROP TABLE epic_run_log;
                     ALTER TABLE epic_run DROP COLUMN integration_pr_floor;
                     ALTER TABLE issue_cache DROP COLUMN body_hash;
                     ALTER TABLE project DROP COLUMN sensitive_paths;
                     DROP TRIGGER pr_files_cleanup;
                     DROP TABLE pr_files;
                     DROP TABLE project_alias;
                     DROP TABLE idea;
                     DROP TABLE idea_source;
                     PRAGMA user_version = 48;",
                    e.id
                ))
                .unwrap();
            (a.id, e.id)
        };
        let hub = Hub::open(&db).unwrap();
        assert_eq!(hub.epic_decisions(ativa, true).unwrap().len(), 1);
        assert!(hub.epic_decisions(encerrada, true).unwrap().is_empty());
        let d = &hub.epic_decisions(encerrada, false).unwrap()[0];
        assert_eq!(
            (d.answer.as_deref(), d.answered_by.as_deref(), d.answered_at),
            (Some("cancelado"), Some("motor"), Some(5))
        );
    }

    /// #341: cancelada (ou concluída), a execução fecha os pedidos
    /// pendentes, pelo motor; os já respondidos ficam como estão.
    #[test]
    fn execucao_encerrada_fecha_os_pedidos_pendentes() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        let p = hub
            .add_epic_decision(
                run.id,
                None,
                EpicDecisionOrigin::PlanoFalhou,
                "sem plano",
                2,
            )
            .unwrap();
        let r = hub
            .add_epic_decision(
                run.id,
                Some(11),
                EpicDecisionOrigin::IssueAlterada,
                "mudou",
                2,
            )
            .unwrap();
        hub.answer_epic_decision(r.id, "manter", "fulano", 3)
            .unwrap();
        hub.set_epic_run_status(run.id, EpicRunStatus::Cancelado, None, None, 4)
            .unwrap();
        assert!(hub.epic_decisions(run.id, true).unwrap().is_empty());
        let p = hub.epic_decision(p.id).unwrap().unwrap();
        assert_eq!(
            (p.answer.as_deref(), p.answered_by.as_deref(), p.answered_at),
            (Some("cancelado"), Some(DECISION_BY_ENGINE), Some(4))
        );
        let r = hub.epic_decision(r.id).unwrap().unwrap();
        assert_eq!(
            (r.answer.as_deref(), r.answered_by.as_deref()),
            (Some("manter"), Some("fulano"))
        );
    }

    #[test]
    fn migracao_46_sobe_um_banco_da_45() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("hub.db");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            for m in &crate::HUB_MIGRATIONS[..45] {
                conn.execute_batch(m).unwrap();
            }
            conn.execute_batch(
                "PRAGMA user_version = 45;
                 INSERT INTO project (key, gh_owner, gh_repo, name, created_at, rev)
                   VALUES ('acme/acme-web', 'acme', 'acme-web', 'acme-web', 1, 1);
                 INSERT INTO autopilot_dependency (project_id, number, blocker, reason, source,
                                                   updated_at)
                   SELECT id, 12, 11, 'antes', 'analysis', 1 FROM project;",
            )
            .unwrap();
        }
        let hub = Hub::open(&db).unwrap();
        let v: i64 = hub
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, crate::HUB_MIGRATIONS.len() as i64);
        let pid = hub.find_project("acme", "acme-web").unwrap().unwrap().id;
        let run = running(&hub, pid);
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        // A manual de `running` prevalece sobre a análise que já existia.
        assert_eq!(plan.edges.len(), 1);
        assert_eq!((plan.edges[0].number, plan.edges[0].blocker), (12, 11));
    }

    #[test]
    fn estado_sobrevive_a_reabrir_o_store() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("hub.db");
        let (run_id, pid) = {
            let hub = Hub::open(&db).unwrap();
            let p = hub
                .add_project(&NewHubProject {
                    owner: "acme".into(),
                    repo: "acme-web".into(),
                    name: "acme-web".into(),
                    base_branch: "develop".into(),
                    protected_branches: vec![],
                })
                .unwrap();
            let run = running(&hub, p.project.id);
            hub.set_epic_node_state(run.id, 11, EpicNodeState::Pronta, None, 4)
                .unwrap();
            hub.add_epic_decision(run.id, Some(12), EpicDecisionOrigin::PlanoErrado, "x", 4)
                .unwrap();
            hub.set_epic_run_status(run.id, EpicRunStatus::Estacionado, None, Some(77), 5)
                .unwrap();
            (run.id, p.project.id)
        };
        let hub = Hub::open(&db).unwrap();
        let run = hub.active_epic_run(pid, 10).unwrap().unwrap();
        assert_eq!(run.id, run_id);
        assert_eq!(
            (run.status, run.resume_at, run.plan_version),
            (EpicRunStatus::Estacionado, Some(77), Some(1))
        );
        assert_eq!(
            hub.epic_node(run_id, 11).unwrap().unwrap().state,
            EpicNodeState::Pronta
        );
        assert_eq!(hub.epic_decisions(run_id, true).unwrap().len(), 1);
        assert_eq!(hub.epic_plan(run_id, 1).unwrap().unwrap().edges.len(), 1);
    }

    #[test]
    fn sub_issues_presas_a_execucao_ativa() {
        use crate::{GithubSnapshot, IssueRow};
        let (hub, pid) = hub();
        let issue = |n: i64, parent: Option<i64>| IssueRow {
            gh_number: n,
            title: format!("ACME-{n}"),
            state: "open".into(),
            url: String::new(),
            updated_at: 1,
            parent_number: parent,
            ..Default::default()
        };
        hub.apply_github(
            &GithubSnapshot {
                project_id: pid,
                issues: vec![issue(10, None), issue(13, Some(10)), issue(20, None)],
                ..Default::default()
            },
            "env-a",
        )
        .unwrap();
        // Planejando: só as filhas do espelho.
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        assert_eq!(hub.epic_run_numbers(pid).unwrap(), [13].into());
        // Rascunho e depois nós.
        hub.save_epic_plan_draft(run.id, &draft(vec![node(11, "opus", &[])]), 2)
            .unwrap();
        assert_eq!(hub.epic_run_numbers(pid).unwrap(), [11, 13].into());
        hub.approve_epic_plan(run.id, &approval(1), 3).unwrap();
        assert_eq!(hub.epic_run_numbers(pid).unwrap(), [11, 13].into());
        // Cancelada: voltam a ser elegíveis.
        hub.set_epic_run_status(run.id, EpicRunStatus::Cancelado, None, None, 4)
            .unwrap();
        assert!(hub.epic_run_numbers(pid).unwrap().is_empty());
    }

    #[test]
    fn plano_da_sessao_substitui_as_arestas_de_analise_do_epico() {
        use crate::{GithubSnapshot, IssueRow};
        let (hub, pid) = hub();
        let issue = |n: i64, parent: Option<i64>| IssueRow {
            gh_number: n,
            title: format!("ACME-{n}"),
            state: "open".into(),
            url: String::new(),
            updated_at: 1,
            parent_number: parent,
            ..Default::default()
        };
        hub.apply_github(
            &GithubSnapshot {
                project_id: pid,
                issues: vec![
                    issue(10, None),
                    issue(11, Some(10)),
                    issue(12, Some(10)),
                    issue(13, Some(10)),
                    issue(20, None),
                ],
                ..Default::default()
            },
            "env-a",
        )
        .unwrap();
        // Arestas de antes: análise da 13 (sai), manual da 12 (fica),
        // análise fora do épico (fica).
        let blocker = |n: i64| BlockerInput {
            number: n,
            reason: format!("precisa da #{n}"),
        };
        hub.insert_analysis_edges(pid, 13, &[blocker(11)], 1)
            .unwrap();
        hub.insert_analysis_edges(pid, 20, &[blocker(11)], 1)
            .unwrap();
        hub.set_dependency_manual(pid, 12, 99, ManualEdit::Add, "manual", 1)
            .unwrap();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        let sn = |n: i64, bs: &[i64]| EpicPlanSessionNode {
            node: node(n, "sonnet", &["crates/x/"]),
            blocked_by: bs.iter().map(|b| blocker(*b)).collect(),
        };
        let input = EpicPlanSessionInput {
            nodes: vec![sn(11, &[]), sn(12, &[11]), sn(13, &[])],
            summary: "resumo".into(),
            proposals: vec![],
        };
        // Nó fora do épico: recusado sem mexer em nada.
        let mut bad = input.clone();
        bad.nodes.push(sn(20, &[]));
        let e = hub
            .save_epic_plan_from_session(run.id, &bad, "s-plano", 2)
            .unwrap_err();
        assert!(e.to_string().contains("fora do épico #10: #20"), "{e}");
        assert_eq!(hub.latest_epic_plan(run.id).unwrap(), None);
        let plan = hub
            .save_epic_plan_from_session(run.id, &input, "s-plano", 3)
            .unwrap();
        assert_eq!(plan.session_id.as_deref(), Some("s-plano"));
        assert_eq!(plan.summary, "resumo");
        let mut edges: Vec<(i64, i64, String)> = hub
            .autopilot_dependencies(pid)
            .unwrap()
            .into_iter()
            .map(|e| (e.number, e.blocker, e.source))
            .collect();
        edges.sort();
        assert_eq!(
            edges,
            vec![
                (12, 11, "analysis".into()),
                (12, 99, "manual".into()),
                (20, 11, "analysis".into()),
            ]
        );
        assert_eq!(
            hub.epic_run(run.id).unwrap().unwrap().status,
            EpicRunStatus::AguardandoAprovacao
        );
        // O rascunho mostra as arestas vivas dos nós.
        assert_eq!(plan.edges.len(), 2);
    }

    #[test]
    fn aguardar_grava_o_bloqueante_na_versao_e_no_projeto() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        assert!(hub.add_epic_plan_blocker(run.id, 11, 11, "x", 4).is_err());
        hub.add_epic_plan_blocker(run.id, 11, 30, "falta a #30", 4)
            .unwrap();
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        assert!(plan
            .edges
            .iter()
            .any(|e| (e.number, e.blocker, e.source.as_str()) == (11, 30, "manual")));
        assert!(hub
            .autopilot_dependencies(pid)
            .unwrap()
            .iter()
            .any(|e| (e.number, e.blocker, e.removed) == (11, 30, false)));
        // A sessão do nó leva à execução.
        hub.update_epic_node(
            run.id,
            12,
            &EpicNodePatch {
                session_id: Some(Some("s-12".into())),
                ..Default::default()
            },
            5,
        )
        .unwrap();
        let (r, n) = hub.epic_node_by_session("s-12").unwrap().unwrap();
        assert_eq!((r.id, n.number), (run.id, 12));
        assert!(hub.epic_node_by_session("s-x").unwrap().is_none());
    }

    #[test]
    fn excluir_o_projeto_apaga_as_execucoes() {
        let (hub, pid) = hub();
        let run = running(&hub, pid);
        hub.add_epic_decision(run.id, Some(11), EpicDecisionOrigin::SemProgresso, "", 4)
            .unwrap();
        hub.delete_project("acme", "acme-web").unwrap();
        assert_eq!(hub.epic_run(run.id).unwrap(), None);
        assert!(hub.epic_nodes(run.id).unwrap().is_empty());
        assert!(hub.epic_decisions(run.id, false).unwrap().is_empty());
        assert_eq!(hub.epic_plan(run.id, 1).unwrap(), None);
    }

    // --- propostas (#444) --------------------------------------------------

    /// `check_draft` exige a proposta completa: modelo, posição, motivo,
    /// áreas válidas, bloqueantes bem formados, divisão de um nó do plano com
    /// as partes de acordo. Os campos de resolução vindos da sessão são
    /// descartados.
    #[test]
    fn rascunho_exige_proposta_completa() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        let with = |f: &dyn Fn(&mut Vec<EpicProposal>)| {
            let mut d = draft(vec![node(11, "opus", &[]), node(12, "opus", &[])]);
            d.proposals = vec![
                proposal("nova", "Migração", None, 0),
                proposal("dividir", "Parte A", Some(12), 1),
            ];
            f(&mut d.proposals);
            d
        };
        let bad: Vec<(&str, EpicPlanDraft)> = vec![
            ("sem modelo", with(&|p| p[0].model = None)),
            ("modelo", with(&|p| p[0].model = Some("gpt".into()))),
            ("esforço", with(&|p| p[0].effort = Some("muito".into()))),
            ("sem posição", with(&|p| p[0].position = None)),
            ("posição negativa", with(&|p| p[0].position = Some(-1))),
            ("sem motivo", with(&|p| p[0].reason = " ".into())),
            ("área absoluta", with(&|p| p[0].areas = vec!["/etc".into()])),
            ("sem título", with(&|p| p[0].title = " ".into())),
            ("tipo", with(&|p| p[0].kind = "juntar".into())),
            ("dividir sem from", with(&|p| p[1].from = None)),
            ("from fora do plano", with(&|p| p[1].from = Some(13))),
            (
                "partes discordam",
                with(&|p| {
                    let mut b = proposal("dividir", "Parte B", Some(12), 2);
                    b.keep_original = true;
                    p.push(b);
                }),
            ),
            (
                "parte espera a original",
                with(&|p| p[1].blocked_by = vec![by_number(12)]),
            ),
            (
                "bloqueante = épico",
                with(&|p| p[0].blocked_by = vec![by_number(10)]),
            ),
            (
                "bloqueante zero",
                with(&|p| p[0].blocked_by = vec![by_number(0)]),
            ),
            (
                "proposta inexistente",
                with(&|p| p[0].blocked_by = vec![by_proposal(2)]),
            ),
            (
                "a própria",
                with(&|p| p[0].blocked_by = vec![by_proposal(0)]),
            ),
            (
                "os dois",
                with(&|p| {
                    p[0].blocked_by = vec![EpicProposalBlocker {
                        number: Some(11),
                        proposal: Some(1),
                        reason: String::new(),
                    }]
                }),
            ),
            (
                "nenhum",
                with(&|p| p[0].blocked_by = vec![EpicProposalBlocker::default()]),
            ),
            ("blocks fora do plano", with(&|p| p[0].blocks = vec![13])),
        ];
        for (why, d) in &bad {
            assert!(
                matches!(
                    hub.save_epic_plan_draft(run.id, d, 2),
                    Err(LedgerError::Invalid(_))
                ),
                "{why}"
            );
        }
        assert_eq!(hub.latest_epic_plan(run.id).unwrap(), None);
        let ok = with(&|p| {
            p[0].areas = vec!["./docs/migracao/".into()];
            p[0].effort = Some("low".into());
            p[0].blocked_by = vec![by_number(11), by_proposal(1)];
            p[0].blocks = vec![12, 12];
            p[0].issue = Some(99);
            p[0].error = Some("x".into());
            p[0].ignored = true;
            p[0].keep_original = true;
        });
        let plan = hub.save_epic_plan_draft(run.id, &ok, 2).unwrap();
        let p = &plan.proposals[0];
        assert_eq!(p.areas, vec!["docs/migracao/".to_string()]);
        assert_eq!(
            (p.model.as_deref(), p.effort.as_deref()),
            (Some("sonnet"), Some("low"))
        );
        assert_eq!(p.blocks, vec![12]);
        assert_eq!(p.blocked_by.len(), 2);
        assert_eq!(
            (p.issue, p.error.as_deref(), p.ignored),
            (None, None, false)
        );
        // keep_original só vale para dividir.
        assert!(!p.keep_original);
        assert!(p.is_pending());
        assert_eq!(plan.proposals[1].from, Some(12));
        // Rascunho: os nós continuam os da sessão; as propostas ficam à parte.
        assert_eq!(numbers_of(&plan), vec![11, 12]);
    }

    /// A aprovação insere as propostas no plano em vigor com o número
    /// provisório e as arestas; a criação troca pelo número real e cria o nó
    /// da execução; a falha fica gravada e o provisório segura o plano.
    #[test]
    fn aprovacao_insere_as_propostas_e_a_criacao_troca_o_numero() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        hub.set_dependency_manual(pid, 12, 11, ManualEdit::Add, "precisa da 11", 1)
            .unwrap();
        let mut d = draft(vec![node(11, "opus", &[]), node(12, "haiku", &[])]);
        let mut mig = proposal("nova", "Migração", None, 0);
        mig.blocks = vec![12];
        let mut docs = proposal("nova", "Docs", None, 5);
        docs.blocked_by = vec![by_proposal(0), by_number(11)];
        d.proposals = vec![mig, docs];
        hub.save_epic_plan_draft(run.id, &d, 2).unwrap();
        // O modelo da proposta muda no rascunho como o de um nó.
        let p = hub
            .set_epic_plan_node_agent(
                run.id,
                proposal_slot(1),
                &IssueAgent {
                    model: Some("haiku".into()),
                    effort: Some("low".into()),
                },
            )
            .unwrap();
        assert_eq!(p.proposals[1].model.as_deref(), Some("haiku"));
        assert!(hub
            .set_epic_plan_node_agent(run.id, proposal_slot(7), &IssueAgent::default())
            .is_err());
        let r = hub.approve_epic_plan(run.id, &approval(1), 3).unwrap();
        assert_eq!(r.status, EpicRunStatus::Executando);
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        // Empate na posição: a proposta entra antes do nó; a ordem é
        // renumerada.
        assert_eq!(numbers_of(&plan), vec![-1, 11, 12, -2]);
        assert_eq!(
            plan.nodes.iter().map(|n| n.position).collect::<Vec<_>>(),
            vec![0, 1, 2, 3]
        );
        let docs = &plan.nodes[3];
        assert_eq!(
            (
                docs.model.as_deref(),
                docs.effort.as_deref(),
                docs.areas.clone()
            ),
            (Some("haiku"), Some("low"), vec!["docs/5/".to_string()])
        );
        assert_eq!(docs.reason, "motivo de Docs");
        assert_eq!(
            edges_of(&plan),
            vec![(-2, -1), (-2, 11), (12, -1), (12, 11)]
        );
        // Só as issues que existem ganham nó na execução.
        let nodes: Vec<i64> = hub
            .epic_nodes(run.id)
            .unwrap()
            .iter()
            .map(|n| n.number)
            .collect();
        assert_eq!(nodes, vec![11, 12]);
        assert_eq!(hub.epic_run_numbers(pid).unwrap(), [11, 12].into());

        let p = hub.resolve_epic_proposal(run.id, 1, 0, Ok(40), 4).unwrap();
        assert_eq!((p.issue, p.is_pending()), (Some(40), false));
        let p = hub
            .resolve_epic_proposal(run.id, 1, 1, Err("403 do GitHub".into()), 4)
            .unwrap();
        assert_eq!((p.issue, p.error.as_deref()), (None, Some("403 do GitHub")));
        assert!(p.is_pending());
        // Já criada: repetir não cria outra.
        let again = hub.resolve_epic_proposal(run.id, 1, 0, Ok(41), 5).unwrap();
        assert_eq!(again.issue, Some(40));
        assert!(hub.resolve_epic_proposal(run.id, 1, 9, Ok(42), 5).is_err());
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        assert_eq!(numbers_of(&plan), vec![40, 11, 12, -2]);
        assert_eq!(
            edges_of(&plan),
            vec![(-2, 11), (-2, 40), (12, 11), (12, 40)]
        );
        let nodes: Vec<(i64, EpicNodeState)> = hub
            .epic_nodes(run.id)
            .unwrap()
            .into_iter()
            .map(|n| (n.number, n.state))
            .collect();
        assert_eq!(
            nodes,
            vec![
                (11, EpicNodeState::Pendente),
                (12, EpicNodeState::Pendente),
                (40, EpicNodeState::Pendente)
            ]
        );
        // Ignorar: a pendente sai do plano com as arestas.
        assert_eq!(
            hub.ignore_pending_epic_proposals(run.id).unwrap(),
            vec!["Docs".to_string()]
        );
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        assert_eq!(numbers_of(&plan), vec![40, 11, 12]);
        assert_eq!(edges_of(&plan), vec![(12, 11), (12, 40)]);
        assert!(plan.proposals[1].ignored && !plan.proposals[1].is_pending());
        assert!(hub
            .ignore_pending_epic_proposals(run.id)
            .unwrap()
            .is_empty());
        // Ignorada não é criada depois.
        let late = hub.resolve_epic_proposal(run.id, 1, 1, Ok(43), 6).unwrap();
        assert_eq!(late.issue, None);
    }

    /// Divisão: sem `keep_original` a original sai do plano, as arestas que
    /// apontavam para ela passam para as partes e as dela somem; com
    /// `keep_original` ela fica, bloqueada pelas partes.
    #[test]
    fn divisao_tira_a_original_e_passa_as_arestas_as_partes() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        hub.set_dependency_manual(pid, 12, 11, ManualEdit::Add, "", 1)
            .unwrap();
        hub.set_dependency_manual(pid, 13, 12, ManualEdit::Add, "", 1)
            .unwrap();
        let mut d = draft(vec![
            node(11, "opus", &[]),
            node(12, "opus", &[]),
            node(13, "opus", &[]),
        ]);
        let mut a = proposal("dividir", "Parte A", Some(12), 1);
        a.blocked_by = vec![by_number(11)];
        let mut b = proposal("dividir", "Parte B", Some(12), 1);
        b.blocked_by = vec![by_proposal(0)];
        d.proposals = vec![a, b];
        hub.save_epic_plan_draft(run.id, &d, 2).unwrap();
        // A tela de aprovação vê o mesmo que a aprovação congela.
        let draft_plan = hub.latest_epic_plan(run.id).unwrap().unwrap();
        let (pn, pe) =
            apply_epic_proposals(&draft_plan.nodes, &draft_plan.edges, &draft_plan.proposals);
        hub.approve_epic_plan(run.id, &approval(1), 3).unwrap();
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        let unprinted = |v: &[EpicPlanNode]| -> Vec<EpicPlanNode> {
            v.iter()
                .map(|n| EpicPlanNode {
                    fingerprint: None,
                    ..n.clone()
                })
                .collect()
        };
        assert_eq!(unprinted(&plan.nodes), unprinted(&pn));
        assert_eq!(plan.edges, pe);
        assert_eq!(numbers_of(&plan), vec![11, -1, -2, 13]);
        assert_eq!(
            edges_of(&plan),
            vec![(-2, -1), (-1, 11), (13, -2), (13, -1)]
        );
        let nodes: Vec<i64> = hub
            .epic_nodes(run.id)
            .unwrap()
            .iter()
            .map(|n| n.number)
            .collect();
        assert_eq!(nodes, vec![11, 13]);

        // keep_original: a original fica, depois das partes.
        let mut kept = draft_plan.proposals.clone();
        for p in &mut kept {
            p.keep_original = true;
        }
        let (n2, e2) = apply_epic_proposals(&draft_plan.nodes, &draft_plan.edges, &kept);
        assert_eq!(
            n2.iter().map(|n| n.number).collect::<Vec<_>>(),
            vec![11, -1, -2, 12, 13]
        );
        let e2: Vec<(i64, i64)> = e2.iter().map(|e| (e.number, e.blocker)).collect();
        assert_eq!(
            e2,
            vec![(-2, -1), (-1, 11), (12, -2), (12, -1), (12, 11), (13, 12)]
        );
        // Partes todas ignoradas: a original fica como estava.
        let mut none = draft_plan.proposals.clone();
        for p in &mut none {
            p.ignored = true;
        }
        let (n3, e3) = apply_epic_proposals(&draft_plan.nodes, &draft_plan.edges, &none);
        assert_eq!(
            (n3, e3),
            (draft_plan.nodes.clone(), draft_plan.edges.clone())
        );

        // Ignorar as partes pendentes depois da aprovação: quem esperava por
        // elas passa a esperar pela original, que saiu do plano.
        assert_eq!(hub.ignore_pending_epic_proposals(run.id).unwrap().len(), 2);
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        assert_eq!(numbers_of(&plan), vec![11, 13]);
        assert_eq!(edges_of(&plan), vec![(13, 12)]);
    }

    /// Uma parte criada segura os dependentes; ignorar a outra não os passa
    /// para a original.
    #[test]
    fn divisao_com_parte_criada_nao_volta_para_a_original() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        hub.set_dependency_manual(pid, 13, 12, ManualEdit::Add, "", 1)
            .unwrap();
        let mut d = draft(vec![node(12, "opus", &[]), node(13, "opus", &[])]);
        d.proposals = vec![
            proposal("dividir", "Parte A", Some(12), 0),
            proposal("dividir", "Parte B", Some(12), 0),
        ];
        hub.save_epic_plan_draft(run.id, &d, 2).unwrap();
        hub.approve_epic_plan(run.id, &approval(1), 3).unwrap();
        hub.resolve_epic_proposal(run.id, 1, 0, Ok(40), 4).unwrap();
        hub.ignore_pending_epic_proposals(run.id).unwrap();
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        assert_eq!(edges_of(&plan), vec![(13, 40)]);
    }

    /// Plano aprovado antes do #444 (propostas sem o nó provisório): a
    /// aprovação antiga já tratou as propostas, e elas não esperam issue.
    #[test]
    fn propostas_de_plano_aprovado_antes_do_444_nao_esperam_issue() {
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        let mut d = draft(vec![node(11, "opus", &[])]);
        d.proposals = vec![proposal("nova", "Docs", None, 1)];
        hub.save_epic_plan_draft(run.id, &d, 2).unwrap();
        hub.approve_epic_plan(run.id, &approval(1), 3).unwrap();
        assert!(hub.epic_plan(run.id, 1).unwrap().unwrap().proposals[0].is_pending());
        hub.conn
            .execute("DELETE FROM epic_plan_node WHERE number < 0", [])
            .unwrap();
        hub.conn
            .execute(
                "DELETE FROM epic_plan_edge WHERE number < 0 OR blocker < 0",
                [],
            )
            .unwrap();
        let plan = hub.epic_plan(run.id, 1).unwrap().unwrap();
        assert!(!plan.proposals[0].is_pending());
    }

    /// A issue que a criação deixou no GitHub sem gravar no plano é achada
    /// no espelho pelo título, entre as sub-issues abertas fora do plano.
    #[test]
    fn issue_orfa_da_proposta_vem_do_espelho() {
        use crate::{GithubSnapshot, IssueRow};
        let (hub, pid) = hub();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        let mut d = draft(vec![node(11, "opus", &[])]);
        d.proposals = vec![
            proposal("nova", "Docs", None, 1),
            proposal("nova", "Estorno", None, 1),
        ];
        hub.save_epic_plan_draft(run.id, &d, 2).unwrap();
        hub.approve_epic_plan(run.id, &approval(1), 3).unwrap();
        let issue = |n: i64, title: &str, updated_at: i64| IssueRow {
            gh_number: n,
            title: title.into(),
            state: "open".into(),
            url: String::new(),
            updated_at,
            parent_number: Some(10),
            ..Default::default()
        };
        hub.apply_github(
            &GithubSnapshot {
                project_id: pid,
                issues: vec![
                    issue(11, "Docs", 5),
                    issue(39, "Estorno", 1),
                    issue(40, "Docs", 5),
                ],
                ..Default::default()
            },
            "env-a",
        )
        .unwrap();
        // 11 está no plano; 39 é anterior à aprovação.
        assert_eq!(hub.epic_proposal_orphan(run.id, 1, 0).unwrap(), Some(40));
        assert_eq!(hub.epic_proposal_orphan(run.id, 1, 1).unwrap(), None);
        hub.resolve_epic_proposal(run.id, 1, 0, Ok(40), 6).unwrap();
        assert_eq!(hub.epic_proposal_orphan(run.id, 1, 0).unwrap(), None);
    }

    /// As sub-issues abertas do épico fora do plano: sem nó, sem resposta
    /// ignorar/fechar nesta execução, sem ser original dividida com parte
    /// viva. O pedido que deixou de valer é encerrado pelo motor.
    #[test]
    fn sub_issues_abertas_fora_do_plano() {
        use crate::{GithubSnapshot, IssueRow};
        let (hub, pid) = hub();
        let issue = |n: i64, state: &str| IssueRow {
            gh_number: n,
            title: format!("ACME-{n}"),
            state: state.into(),
            url: String::new(),
            updated_at: 1,
            parent_number: (n != 10).then_some(10),
            ..Default::default()
        };
        hub.apply_github(
            &GithubSnapshot {
                project_id: pid,
                issues: vec![
                    issue(10, "open"),
                    issue(11, "open"),
                    issue(12, "open"),
                    issue(13, "open"),
                    issue(14, "closed"),
                    issue(15, "open"),
                    issue(16, "open"),
                ],
                ..Default::default()
            },
            "env-a",
        )
        .unwrap();
        let run = hub.create_epic_run(&new_run(pid, 10, "env-a"), 1).unwrap();
        // Sem plano aprovado: nada.
        assert!(hub.epic_outside_plan(run.id).unwrap().is_empty());
        let mut d = draft(vec![node(11, "opus", &[]), node(12, "opus", &[])]);
        d.proposals = vec![proposal("dividir", "Parte", Some(12), 1)];
        hub.save_epic_plan_draft(run.id, &d, 2).unwrap();
        hub.approve_epic_plan(run.id, &approval(1), 3).unwrap();
        // 12 dividida (parte pendente) conta como do plano; 14 fechada.
        assert_eq!(hub.epic_outside_plan(run.id).unwrap(), [13, 15, 16].into());
        let ask = |n: i64| {
            hub.add_epic_decision(
                run.id,
                Some(n),
                EpicDecisionOrigin::IssueForaDoPlano,
                "fora",
                4,
            )
            .unwrap()
        };
        assert_eq!(ask(13).options, vec!["incluir", "ignorar", "fechar"]);
        let d15 = ask(15);
        let d16 = ask(16);
        hub.answer_epic_decision(d15.id, "ignorar", "fulano", 5)
            .unwrap();
        hub.answer_epic_decision(d16.id, "fechar", "fulano", 5)
            .unwrap();
        assert_eq!(hub.epic_outside_plan(run.id).unwrap(), [13].into());
        // A parte ignorada: a original volta a aparecer.
        hub.ignore_pending_epic_proposals(run.id).unwrap();
        assert_eq!(hub.epic_outside_plan(run.id).unwrap(), [12, 13].into());
        // O pedido que deixou de valer fecha pelo motor; sem pendente, nada.
        let done = hub
            .resolve_pending_epic_decision(
                run.id,
                Some(13),
                EpicDecisionOrigin::IssueForaDoPlano,
                6,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            (done.answer.as_deref(), done.answered_by.as_deref()),
            (Some(DECISION_RESOLVED), Some(DECISION_BY_ENGINE))
        );
        assert!(hub
            .resolve_pending_epic_decision(
                run.id,
                Some(13),
                EpicDecisionOrigin::IssueForaDoPlano,
                7
            )
            .unwrap()
            .is_none());
    }
}
