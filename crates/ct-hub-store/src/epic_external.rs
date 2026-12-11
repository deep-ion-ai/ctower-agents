//! A espera da execução de épico por issue fora do épico (#441): a aresta do
//! plano cujo bloqueante não é nó do plano (a sub-issue de outro épico, por
//! exemplo). A regra de prontidão é a do motor (mesclado na base ou
//! concluído, [`Hub::autopilot_blocker_states`]); aqui só se descreve a
//! espera para a tela e para a sala de controle.
//!
//! - [`external_pending`]: os bloqueantes externos não prontos de um nó cujos
//!   bloqueantes internos já estão todos mesclados (o nó espera **só** por
//!   fora do épico). O motor usa a mesma função para gravar os eventos.
//! - [`external_stop`]: a execução parada por fora do épico: todo nó do
//!   plano não mesclado está `pendente` (nada vivo, pronto ou bloqueado) e
//!   ao menos um espera só por bloqueante externo. Os nós que dependem de
//!   outro nó parado também ficam, porque nada anda sem a issue externa.

use super::Hub;
use crate::{BlockerState, EpicNode, EpicPlan, HubProject, Result};
use ct_core::EpicNodeState;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Um bloqueante fora do épico citado no plano.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EpicExternalBlocker {
    pub number: i64,
    /// Referência (`owner/repo#n` ou `PROJ-n`).
    pub item_ref: String,
    /// Título no espelho; `None` = fora do espelho.
    pub title: Option<String>,
    /// Épico-pai no espelho; `None` = sem pai ou fora do espelho.
    pub parent: Option<i64>,
    /// `Ready` = mesclado na base ou concluído; `Pending` = no espelho e
    /// ainda não pronto; `Unknown` = fora do espelho (bloqueia).
    pub state: BlockerState,
    /// Link da issue no rastreador; `None` = fora do espelho.
    pub url: Option<String>,
    /// Sub-issues do plano que dependem dele, em ordem.
    pub blocks: Vec<i64>,
}

/// Os bloqueantes do plano que não são nós dele.
pub fn external_cited(plan: &EpicPlan) -> BTreeSet<i64> {
    let in_plan: BTreeSet<i64> = plan.nodes.iter().map(|n| n.number).collect();
    plan.edges
        .iter()
        .map(|e| e.blocker)
        .filter(|b| !in_plan.contains(b))
        .collect()
}

/// Os bloqueantes externos não prontos de `number` quando todos os internos
/// estão mesclados (`merged`); vazio se algum interno falta ou se nenhum
/// externo segura o nó. Ordem crescente.
pub fn external_pending(
    plan: &EpicPlan,
    number: i64,
    merged: impl Fn(i64) -> bool,
    ready: impl Fn(i64) -> bool,
) -> Vec<i64> {
    let in_plan: BTreeSet<i64> = plan.nodes.iter().map(|n| n.number).collect();
    let blockers: BTreeSet<i64> = plan
        .edges
        .iter()
        .filter(|e| e.number == number && e.blocker != number)
        .map(|e| e.blocker)
        .collect();
    if blockers.iter().any(|b| in_plan.contains(b) && !merged(*b)) {
        return Vec::new();
    }
    blockers
        .into_iter()
        .filter(|b| !in_plan.contains(b) && !ready(*b))
        .collect()
}

/// A execução parada só por bloqueante fora do épico (veja o módulo): os
/// bloqueantes que a seguram, em ordem; vazio = não está parada por isso.
/// Não olha o status da execução: quem chama confere o `executando`.
pub fn external_stop(plan: &EpicPlan, nodes: &[EpicNode], ready: impl Fn(i64) -> bool) -> Vec<i64> {
    let state: BTreeMap<i64, EpicNodeState> = nodes.iter().map(|n| (n.number, n.state)).collect();
    let merged = |n: i64| state.get(&n) == Some(&EpicNodeState::Mesclada);
    let rest: Vec<i64> = plan
        .nodes
        .iter()
        .map(|n| n.number)
        .filter(|n| !merged(*n))
        .collect();
    if rest.is_empty()
        || rest
            .iter()
            .any(|n| state.get(n) != Some(&EpicNodeState::Pendente))
    {
        return Vec::new();
    }
    let held: BTreeSet<i64> = rest
        .iter()
        .flat_map(|n| external_pending(plan, *n, merged, &ready))
        .collect();
    held.into_iter().collect()
}

impl Hub {
    /// Os bloqueantes fora do épico citados em `plan`, com o estado de
    /// prontidão do motor e o que o espelho sabe deles.
    pub fn epic_external_blockers(
        &self,
        p: &HubProject,
        plan: &EpicPlan,
    ) -> Result<Vec<EpicExternalBlocker>> {
        let cited = external_cited(plan);
        if cited.is_empty() {
            return Ok(Vec::new());
        }
        let states = self.autopilot_blocker_states(p.id, &p.base_branch, &cited)?;
        let mut out = Vec::new();
        for n in cited {
            let issue = self.get_issue(p.id, n)?;
            let blocks: BTreeSet<i64> = plan
                .edges
                .iter()
                .filter(|e| e.blocker == n)
                .map(|e| e.number)
                .collect();
            out.push(EpicExternalBlocker {
                number: n,
                item_ref: p.item_ref(n),
                title: issue.as_ref().map(|i| i.title.clone()),
                parent: issue.as_ref().and_then(|i| i.parent_number),
                state: states.get(&n).copied().unwrap_or(BlockerState::Unknown),
                url: issue
                    .as_ref()
                    .map(|i| i.url.clone())
                    .filter(|u| !u.is_empty()),
                blocks: blocks.into_iter().collect(),
            });
        }
        Ok(out)
    }

    /// Os bloqueantes externos que seguram a execução (veja
    /// [`external_stop`]), com o estado do espelho.
    pub fn epic_external_stop(
        &self,
        p: &HubProject,
        plan: &EpicPlan,
        nodes: &[EpicNode],
    ) -> Result<Vec<i64>> {
        let cited = external_cited(plan);
        if cited.is_empty() {
            return Ok(Vec::new());
        }
        let states = self.autopilot_blocker_states(p.id, &p.base_branch, &cited)?;
        Ok(external_stop(plan, nodes, |b| {
            states.get(&b) == Some(&BlockerState::Ready)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EpicPlanEdge, EpicPlanNode};
    use ct_core::EpicPlanState;

    /// 11 → 12 → 13, e a 13 também depende da #4 (fora do épico).
    fn plan() -> EpicPlan {
        let node = |n: i64| EpicPlanNode {
            number: n,
            position: n,
            model: None,
            effort: None,
            areas: vec![],
            reason: String::new(),
            fingerprint: None,
        };
        let edge = |n: i64, b: i64| EpicPlanEdge {
            number: n,
            blocker: b,
            reason: String::new(),
            source: "manual".into(),
        };
        EpicPlan {
            run_id: 1,
            version: 1,
            state: EpicPlanState::Aprovado,
            summary: String::new(),
            nodes: vec![node(11), node(12), node(13)],
            edges: vec![edge(12, 11), edge(13, 12), edge(13, 4)],
            proposals: vec![],
            session_id: None,
            created_at: 0,
            approved_at: None,
            approved_by: None,
        }
    }

    fn nodes(states: &[(i64, EpicNodeState)]) -> Vec<EpicNode> {
        states
            .iter()
            .map(|(n, s)| EpicNode {
                run_id: 1,
                number: *n,
                state: *s,
                prev_state: None,
                session_id: None,
                worktree: None,
                pr: None,
                attempts: 0,
                assumed_since: None,
                reason: None,
                rebase_head: None,
                rebase_at: None,
                updated_at: 0,
            })
            .collect()
    }

    #[test]
    fn citados_e_pendentes_so_com_os_internos_mesclados() {
        let p = plan();
        assert_eq!(external_cited(&p), BTreeSet::from([4]));
        // A 12 falta: a 13 ainda espera um interno.
        assert!(external_pending(&p, 13, |n| n == 11, |_| false).is_empty());
        assert_eq!(external_pending(&p, 13, |n| n <= 12, |_| false), vec![4]);
        assert!(external_pending(&p, 13, |n| n <= 12, |b| b == 4).is_empty());
        assert!(external_pending(&p, 12, |_| true, |_| false).is_empty());
    }

    #[test]
    fn parada_so_quando_nada_mais_anda() {
        use EpicNodeState::*;
        let p = plan();
        let wait = nodes(&[(11, Mesclada), (12, Mesclada), (13, Pendente)]);
        assert_eq!(external_stop(&p, &wait, |_| false), vec![4]);
        assert!(external_stop(&p, &wait, |b| b == 4).is_empty());
        // Algo vivo ou pronto: ainda anda.
        let live = nodes(&[(11, Mesclada), (12, EmPr), (13, Pendente)]);
        assert!(external_stop(&p, &live, |_| false).is_empty());
        let ready = nodes(&[(11, Mesclada), (12, Mesclada), (13, Pronta)]);
        assert!(external_stop(&p, &ready, |_| false).is_empty());
        // Tudo mesclado: nada a esperar.
        let done = nodes(&[(11, Mesclada), (12, Mesclada), (13, Mesclada)]);
        assert!(external_stop(&p, &done, |_| false).is_empty());
    }
}
