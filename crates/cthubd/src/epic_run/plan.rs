//! A decisão do motor de execução de épico (#297, épico #295), pura: recebe
//! a fotografia de uma execução ([`Snapshot`]) e devolve o que fazer
//! ([`Outcome`]). Sem I/O nem relógio: os testes montam a fotografia à mão.
//! Segue o formato do agendador do piloto automático
//! ([`crate::autopilot::plan`]) e reusa o fechamento do PR dele
//! ([`close_decision`]).
//!
//! # Regras
//!
//! - **Plano:** só a versão aprovada em vigor (congelada). Sem ela
//!   (`planejando`), nada. Ciclo nas arestas do plano: nenhum início, e os
//!   nós do ciclo saem em [`Outcome::cycle`].
//! - **Pronta:** todos os bloqueantes do nó estão `mesclada` na `wip`; um
//!   bloqueante fora do épico conta quando está mesclado na base ou
//!   concluído ([`Snapshot::external`]). Pronta que deixa de estar volta a
//!   `pendente`.
//! - **Espera externa (#441):** o nó pendente cujos bloqueantes do épico já
//!   estão mesclados e que espera só por bloqueante fora dele grava o evento
//!   `external_wait`; quando deixa de esperar, `external_ready`. Um por
//!   transição ([`Snapshot::external_waiting`]), não a cada ciclo.
//! - **Início:** só com a execução em `executando`, o ambiente online, a
//!   conta sem janela esgotada, vaga em `max_parallel` (nós vivos:
//!   [`EpicNodeState::is_live`]) e nenhuma área sobreposta à de outro nó
//!   vivo ([`areas_overlap`]; nó sem áreas não conflita; o `bloqueada` com
//!   sessão ou PR conta como vivo). Na ordem de início ([`start_order`],
//!   #398): onda, depois quantas sub-issues o nó destrava, depois a posição
//!   no plano; com o modelo e o esforço do nó. Nó com pedido de decisão
//!   pendente não inicia.
//! - **Fechamento:** o do #184 com a base `wip/<épico>`: CI falho pede
//!   correção e conta tentativa; thread de colaborador pede correção; verde
//!   pede merge com rebase. Tentativas esgotadas ou PR parado viram pedido
//!   de decisão (`ci_esgotado`, `sem_progresso`) e o nó fica `bloqueada`; a
//!   sessão continua viva para quem quiser assumir.
//! - **Merge:** PR da sub-issue mesclado na `wip` marca o nó `mesclada` e
//!   encerra a sessão; com a sessão já encerrada, pede a remoção do
//!   worktree ([`Action::RemoveWorktree`], uma vez: o runner limpa o
//!   `worktree` do nó com qualquer resultado).
//! - **Rebase:** depois de cada merge na `wip`, cada nó `em_pr` ganha um
//!   pedido de rebase, enviado com a sessão ociosa. Head novo no PR limpa o
//!   pedido; sem head novo depois do prazo de ociosidade, pedido de decisão
//!   `conflito_rebase`.
//! - **Assumida (#301):** entrada humana na sessão (o teclado da UI, não o
//!   texto do motor) depois do último "devolver ao motor" marca o nó
//!   `assumida`. Assumido, nada vai à sessão, ela não é encerrada nem conta
//!   sem progresso. O merge ainda marca o nó.
//! - **Sem progresso:** sessão do nó sumida (ou que não aparece
//!   [`START_GRACE_MS`] depois do início) ou ociosa sem PR por
//!   `idle_timeout_min`.
//! - **Sub-issue alterada** depois do plano (impressão digital diferente
//!   da congelada): pedido `issue_alterada`, sem parar o nó.
//! - **Orçamento:** com a janela de 5h ou a semanal em 100% antes do reset,
//!   a execução que roda estaciona com `resume_at = resets_at +`
//!   [`RESUME_MARGIN_MS`]. Pausada ou estacionada, as sessões ociosas
//!   estacionam (nó `estacionada`) e nada inicia. A estacionada retoma no
//!   `resume_at` (se a conta não esgotou de novo, senão adia), e os nós
//!   estacionados voltam antes de qualquer início, que só vem no ciclo
//!   seguinte. Pausa manual tem precedência: não retoma sozinha.
//! - **Propostas (#444):** a aprovação as põe no plano com número
//!   provisório (negativo) até a issue existir; o provisório nunca fica
//!   `mesclada`, então segura os dependentes e a integração. Proposta ainda
//!   sem issue [`PROPOSAL_GRACE_MS`] depois da aprovação (ou da última
//!   resposta), sem pedido pendente, vira `proposta_falhou`; o pedido sem
//!   proposta pendente é encerrado pelo motor.
//! - **Fora do plano (#444):** sub-issue aberta do épico fora do plano
//!   ([`Snapshot::outside`]) vira `issue_fora_do_plano` com a execução em
//!   `executando`; o pedido da que deixou de estar fora é encerrado pelo
//!   motor.
//! - **Integração (#302):** todos os nós do plano `mesclada`, e nenhuma
//!   sub-issue aberta fora do plano (#444) → `integrando`.
//!   Sem PR do épico aberto (`wip` → base), o motor inicia a sessão de
//!   integração (e a reinicia se ela sumir). Com o PR aberto, a execução vai
//!   a `aguardando_merge`: falha de CI e review de colaborador voltam à
//!   sessão (com tentativas), mas o merge nunca é pedido, e o PR verde
//!   esperando o humano não conta como parado. PR mesclado → `concluido`
//!   (a sessão é encerrada); fechado sem merge → `integrando` de novo.

use crate::autopilot::deps::cycle_members;
use crate::autopilot::plan::{
    close_decision, CloseInput, CloseStep, CloseTexts, Closing, Exhausted, ResumeVia, SendKind,
    BLOCK_ATTEMPTS,
};
use ct_core::{areas_overlap, EpicDecisionOrigin, EpicNodeState, EpicRunStatus, SessionState};
use ct_hub_store::{CloseState, EpicNode, EpicPlan, EpicProposal, EpicRun};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Folga depois do `resets_at` antes de retomar: o relógio do hub e o da
/// conta podem divergir.
pub const RESUME_MARGIN_MS: i64 = 5 * 60_000;
/// Sessão rodando parada num pedido ao humano (permissão, pergunta) por
/// este tempo vira pedido de decisão (#341).
pub const WAITING_HUMAN_MS: i64 = 5 * 60_000;
/// Sessão de plano (ou de integração sem PR) ociosa por este tempo, sem
/// gravar o plano (abrir o PR), vira pedido de decisão (#400).
pub const IDLE_NO_SAVE_MS: i64 = 15 * 60_000;
/// Teto de duração da sessão de plano (#400): passou disso, vira pedido de
/// decisão, mesmo que a sessão pareça trabalhar.
pub const PLAN_SESSION_MAX_MS: i64 = 60 * 60_000;
/// Retomadas automáticas de sessão interrompida por nó, por hora (#341):
/// além disso, a sessão que cai de novo vira pedido de decisão.
pub const REVIVE_MAX_PER_HOUR: usize = 3;
/// Nó iniciado cuja sessão o hub ainda não conhece conta como iniciando
/// por este tempo; depois, sem progresso.
pub const START_GRACE_MS: i64 = 10 * 60_000;
/// Proposta aprovada ainda sem issue por este tempo depois da aprovação (ou
/// da última resposta a `proposta_falhou`), sem pedido pendente, vira o
/// pedido (#444): a criação caiu no meio (hub reiniciado) ou a falha não
/// abriu o pedido.
pub const PROPOSAL_GRACE_MS: i64 = 10 * 60_000;

/// O texto do pedido `proposta_falhou` (#444): as propostas `failed` do
/// plano do épico `epic` ainda sem issue, com o erro de cada uma.
pub fn proposal_failure_text(epic: &str, failed: &[&EpicProposal]) -> String {
    let list = failed
        .iter()
        .map(|p| match &p.error {
            Some(e) => format!("\"{}\" ({e})", p.title),
            None => format!("\"{}\" (a criação não terminou)", p.title),
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "{epic}: {} do plano aprovado {} sem a issue: {list}. Até a issue existir, o que depende \
         dela espera e a integração não começa. Tentar de novo, ignorar (seguir sem ela) ou \
         replanejar?",
        if failed.len() == 1 {
            "a proposta".to_string()
        } else {
            format!("{} propostas", failed.len())
        },
        if failed.len() == 1 {
            "ficou"
        } else {
            "ficaram"
        },
    )
}

/// O texto do pedido `issue_fora_do_plano` (#444) da sub-issue `slug`.
pub fn outside_plan_text(slug: &str) -> String {
    format!(
        "{slug} é sub-issue aberta do épico e está fora do plano aprovado. Incluir (replanejar), \
         ignorar nesta execução ou fechar a issue? A integração espera a resposta."
    )
}

/// Instrução fixa do pedido de correção da execução de épico.
pub const EPIC_FEEDBACK_REQUEST: &str = "Execução de épico do Control Tower: o PR desta \
sub-issue precisa de correção (checks do CI falharam ou há review de colaborador pendente). \
Corrija, faça push na mesma branch e responda nas threads de review. Use as ferramentas \
pr_feedback e pr_check_log do Control Tower para ver os detalhes e os logs dos checks. Não \
mescle o PR agora: o hub pede o merge quando o CI passar.";

/// O pedido de merge: CI verde no PR `n`, base `branch` (a `wip`).
pub fn epic_merge_text(n: i64, branch: &str) -> String {
    format!(
        "Execução de épico do Control Tower: CI verde no PR #{n}, sem review pendente. Mescle \
         o PR #{n} na {branch} com `gh pr merge {n} --rebase` e encerre (não mescle em outra \
         branch nem abra outro PR)."
    )
}

/// Os textos do fechamento na execução de épico.
pub const EPIC_TEXTS: CloseTexts = CloseTexts {
    request: EPIC_FEEDBACK_REQUEST,
    merge: epic_merge_text,
};

/// O pedido de rebase depois do merge de `merged` na `wip`.
pub fn rebase_text(pr: i64, wip: &str, merged: &[i64]) -> String {
    let which = merged
        .iter()
        .map(|n| format!("#{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Execução de épico do Control Tower: {which} foi mesclada na {wip}. Atualize o PR \
         #{pr} com rebase na {wip} (git fetch, git rebase origin/{wip}, resolva os conflitos e \
         faça git push --force-with-lease na mesma branch). Não mescle o PR: o hub pede o \
         merge quando o CI passar."
    )
}

/// A sessão de um nó como o hub a conhece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnap {
    pub state: SessionState,
    /// Ociosa desde (só com `state` = `idle`).
    pub idle_since: Option<i64>,
    /// Última entrada humana pelo teclado da UI (#301).
    pub human_input_at: Option<i64>,
    /// O agente pediu algo ao humano (permissão, pergunta) e nada aconteceu
    /// na sessão depois: desde quando e a mensagem (#341).
    pub waiting: Option<(i64, String)>,
    /// A última vez que a sessão passou a `running` (#341).
    pub running_at: Option<i64>,
    /// Quando a sessão começou (#400); `None` = desconhecido.
    pub started_at: Option<i64>,
}

/// A sessão de plano ou de integração da execução parada sem avisar (#400):
/// o texto do pedido `sem_progresso` (da execução, sem sub-issue), ou `None`
/// se a sessão segue bem.
///
/// - parada num pedido ao humano (permissão, pergunta) por
///   [`WAITING_HUMAN_MS`] sem entrada humana depois;
/// - ociosa por [`IDLE_NO_SAVE_MS`] (só com `check_idle`: a integração com o
///   PR aberto fica ociosa à espera do CI e do merge);
/// - mais de `max_ms` de duração (`None` = sem teto).
///
/// `floor` = quando o desenvolvedor respondeu o último pedido deste tipo
/// (assumir): os prazos contam daí, para o pedido não voltar na hora.
pub fn run_session_stall(
    now: i64,
    x: &SessionSnap,
    label: &str,
    floor: i64,
    check_idle: bool,
    max_ms: Option<i64>,
) -> Option<String> {
    if let Some((at, message)) = &x.waiting {
        let answered = x.human_input_at.is_some_and(|h| h >= *at);
        if !answered && now - (*at).max(floor) >= WAITING_HUMAN_MS {
            let what = if message.is_empty() {
                "pediu uma resposta".to_string()
            } else {
                format!("pediu uma resposta (\"{message}\")")
            };
            return Some(format!(
                "{label}: a sessão {what} e está parada esperando você. Assuma para responder \
                 no terminal ou reinicie a sessão; para desistir, cancele a execução."
            ));
        }
    }
    if check_idle && x.state == SessionState::Idle {
        if let Some(since) = x.idle_since {
            if now - since.max(floor) >= IDLE_NO_SAVE_MS {
                return Some(format!(
                    "{label}: a sessão está ociosa há mais de {} min e não terminou o trabalho. \
                     Assuma para ver o que houve, reinicie a sessão ou cancele a execução.",
                    IDLE_NO_SAVE_MS / 60_000
                ));
            }
        }
    }
    if let (Some(max), Some(start)) = (max_ms, x.started_at) {
        if now - start.max(floor) >= max {
            return Some(format!(
                "{label}: a sessão passou de {} min sem terminar. Assuma para ver o que houve, \
                 reinicie a sessão ou cancele a execução.",
                max / 60_000
            ));
        }
    }
    None
}

/// O que o hub sabe de uma sub-issue do plano.
#[derive(Debug, Clone, Default)]
pub struct ItemSnap {
    /// Título no espelho; `None` = fora do espelho.
    pub title: Option<String>,
    /// Impressão digital agora (`ct_hub_store::epic_issue_fingerprint`);
    /// `None` = fora do espelho ou espelho ainda sem o hash do corpo.
    pub fingerprint: Option<String>,
    /// PR aberto da sub-issue contra a `wip`, com os checks, o feedback e o
    /// estado do fechamento.
    pub open: Option<Closing>,
    /// PR da sub-issue mesclado na `wip`.
    pub merged: Option<i64>,
    /// Hora do merge desse PR (o `updated_at` do espelho, que o merge
    /// move): o evento do nó `mesclada` traz quanto o motor levou para
    /// perceber (#399).
    pub merged_at: Option<i64>,
}

/// A integração do épico (#302).
#[derive(Debug, Clone, Default)]
pub struct IntegrationSnap {
    /// Sessão de integração (a de `EpicRun::integration_session`) como o
    /// hub a conhece; `None` com a sessão gravada = ainda desconhecida.
    pub session: Option<SessionSnap>,
    /// PR do épico (`wip` → base) aberto, com o fechamento.
    pub open: Option<Closing>,
    /// PR do épico desta execução mesclado na base (o número). O de uma
    /// execução anterior, até o piso da execução, não conta (#396).
    pub merged: Option<i64>,
}

/// Fotografia de uma execução para uma decisão.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub now: i64,
    pub run: EpicRun,
    /// Versão aprovada em vigor; `None` = nenhuma ainda.
    pub plan: Option<EpicPlan>,
    pub nodes: Vec<EpicNode>,
    /// Branch de integração do épico (`wip/<épico>`).
    pub wip: String,
    pub items: BTreeMap<i64, ItemSnap>,
    /// Bloqueantes fora do épico: `true` = mesclado na base ou concluído.
    /// Ausente = desconhecido, bloqueia.
    pub external: BTreeMap<i64, bool>,
    /// Nós cujo último evento da espera externa é `external_wait` (#441):
    /// o motor grava a transição uma vez, não a cada ciclo.
    pub external_waiting: BTreeSet<i64>,
    /// Sessões dos nós, por id.
    pub sessions: BTreeMap<String, SessionSnap>,
    pub env_online: bool,
    /// Janela esgotada da conta do ambiente.
    pub exhausted: Option<Exhausted>,
    /// Pedidos de decisão pendentes (nó, origem).
    pub pending: HashSet<(Option<i64>, EpicDecisionOrigin)>,
    pub max_ci_attempts: u32,
    /// Prazo sem progresso (min); 0 = nunca.
    pub idle_timeout_min: u32,
    /// Último "devolver ao motor" de cada nó (#301): entrada humana antes
    /// disso não assume de novo.
    pub handback_at: BTreeMap<i64, i64>,
    pub integration: IntegrationSnap,
    /// Retomadas automáticas de cada nó na última hora (#341).
    pub revivals: BTreeMap<i64, usize>,
    /// Quando o desenvolvedor respondeu o último `sem_progresso` da execução
    /// (sem sub-issue; #400): os prazos da sessão de plano e da de
    /// integração contam daí. 0 = nunca.
    pub stall_floor: i64,
    /// Sub-issues abertas do épico fora do plano em vigor (#444,
    /// `Hub::epic_outside_plan`).
    pub outside: BTreeSet<i64>,
    /// Quando o desenvolvedor respondeu o último `proposta_falhou` (#444): o
    /// prazo das propostas ainda sem issue conta daí. 0 = nunca.
    pub proposal_floor: i64,
}

/// Uma ação do ciclo. `message` vai para os eventos da execução.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Muda o status da execução.
    Status {
        to: EpicRunStatus,
        reason: Option<String>,
        resume_at: Option<i64>,
        message: String,
    },
    /// Adia a retomada da execução estacionada.
    Reschedule { resume_at: i64, message: String },
    /// Muda o estado do nó; com `pr`, grava o PR.
    Node {
        number: i64,
        to: EpicNodeState,
        pr: Option<i64>,
        reason: Option<String>,
        message: String,
    },
    /// Inicia a sessão do nó (o runner grava `em_execucao` e a sessão).
    Start {
        number: i64,
        title: String,
        model: String,
        effort: Option<String>,
        message: String,
    },
    /// Retoma (`session.resume`) a sessão interrompida do nó (#341): o
    /// ambiente reiniciou ou o processo caiu. O runner troca a sessão do nó
    /// pela nova; a retomada recusada vira pedido `sem_progresso`.
    Revive {
        number: i64,
        session_id: String,
        message: String,
    },
    /// Volta o nó estacionado ao estado de antes e retoma a sessão.
    Unpark {
        number: i64,
        session_id: String,
        via: ResumeVia,
        message: String,
    },
    /// Texto do fechamento à sessão (`session.continue`) e o estado novo.
    Send {
        number: i64,
        session_id: String,
        kind: SendKind,
        close: CloseState,
        text: String,
        message: String,
    },
    /// Grava o estado do fechamento sem enviar.
    Track { number: i64, close: CloseState },
    /// Pedido de rebase: com `session_id`, envia o texto agora e grava
    /// `rebase_at`; sem, só grava o pedido pendente (`rebase_head`).
    Rebase {
        number: i64,
        session_id: Option<String>,
        head: String,
        text: String,
        message: String,
    },
    /// O PR andou depois do pedido: limpa o rebase pendente.
    RebaseDone { number: i64 },
    /// Encerra a sessão do nó mesclado.
    End {
        number: i64,
        session_id: String,
        message: String,
    },
    /// Remove o worktree do nó mesclado (o runner limpa o `worktree` do nó
    /// com qualquer resultado; recusado, o motivo fica no nó).
    RemoveWorktree {
        number: i64,
        worktree: String,
        message: String,
    },
    /// Inicia a sessão de integração do épico (#302).
    StartIntegration { message: String },
    /// A sessão de integração sumiu: limpa para reiniciar no próximo ciclo.
    ClearIntegration { message: String },
    /// Encerra a sessão de integração (épico mesclado).
    EndIntegration { session_id: String, message: String },
    /// Texto do fechamento do PR do épico à sessão de integração.
    IntegrationSend {
        session_id: String,
        close: CloseState,
        text: String,
        message: String,
    },
    /// Regrava a impressão digital da sub-issue no plano em vigor, no
    /// formato novo (#397), sem pedir decisão: a congelada na aprovação é do
    /// formato antigo (com `updated_at`) e não se compara com a nova.
    MigrateFingerprint {
        number: i64,
        fingerprint: String,
        message: String,
    },
    /// O nó passou a esperar só por bloqueante fora do épico (`waiting`,
    /// com os bloqueantes) ou deixou de esperar (#441). O runner grava o
    /// evento `external_wait` ou `external_ready`.
    ExternalWait {
        number: i64,
        waiting: bool,
        blockers: Vec<i64>,
        message: String,
    },
    /// Pedido de decisão ao desenvolvedor; com `block`, o nó fica
    /// `bloqueada`.
    Ask {
        number: Option<i64>,
        origin: EpicDecisionOrigin,
        block: bool,
        text: String,
    },
    /// Encerra pelo motor o pedido pendente que deixou de valer (#444).
    Resolve {
        number: Option<i64>,
        origin: EpicDecisionOrigin,
        message: String,
    },
}

/// O resultado de um ciclo.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    pub actions: Vec<Action>,
    /// Nós em ciclo no grafo do plano (nada inicia).
    pub cycle: BTreeSet<i64>,
    /// Por que nada inicia agora (`paused`, `parked`, `exhausted`,
    /// `env_offline`, `cycle`, `full`, `resuming`, `status`); `None` = pode
    /// iniciar (ou iniciou).
    pub blocked: Option<&'static str>,
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// O status para onde a execução volta depois de pausada ou estacionada.
fn back_status(all_merged: bool) -> EpicRunStatus {
    if all_merged {
        EpicRunStatus::Integrando
    } else {
        EpicRunStatus::Executando
    }
}

/// A ordem de início entre as prontas (#398): **onda** (profundidade no
/// grafo de bloqueio do plano, a mesma da tela de aprovação: sem bloqueante
/// no plano é a onda 0, e cada nó fica uma onda depois do bloqueante mais
/// tardio; bloqueante fora do plano não conta), depois **quantas sub-issues
/// o nó destrava** (descendentes no grafo, mais primeiro), depois a
/// `position` do plano. Nós de um ciclo vão para o fim (com ciclo nada
/// inicia, mas a ordem fica total).
pub fn start_order(plan: &EpicPlan) -> Vec<i64> {
    let in_plan: BTreeSet<i64> = plan.nodes.iter().map(|n| n.number).collect();
    let mut blockers: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut dependents: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for e in &plan.edges {
        if in_plan.contains(&e.number) && in_plan.contains(&e.blocker) && e.number != e.blocker {
            blockers.entry(e.number).or_default().push(e.blocker);
            dependents.entry(e.blocker).or_default().push(e.number);
        }
    }
    const CYCLE: usize = usize::MAX;
    fn depth(
        n: i64,
        blockers: &BTreeMap<i64, Vec<i64>>,
        memo: &mut BTreeMap<i64, usize>,
        visiting: &mut BTreeSet<i64>,
    ) -> usize {
        if let Some(d) = memo.get(&n) {
            return *d;
        }
        if !visiting.insert(n) {
            return CYCLE;
        }
        let mut d = 0;
        for b in blockers.get(&n).into_iter().flatten() {
            let bd = depth(*b, blockers, memo, visiting);
            if bd == CYCLE {
                d = CYCLE;
                break;
            }
            d = d.max(bd + 1);
        }
        visiting.remove(&n);
        memo.insert(n, d);
        d
    }
    let mut memo = BTreeMap::new();
    let unlocks = |n: i64| {
        let mut seen: BTreeSet<i64> = BTreeSet::new();
        let mut stack = vec![n];
        while let Some(x) = stack.pop() {
            for d in dependents.get(&x).into_iter().flatten() {
                if *d != n && seen.insert(*d) {
                    stack.push(*d);
                }
            }
        }
        seen.len()
    };
    let mut keyed: Vec<(usize, std::cmp::Reverse<usize>, i64, usize, i64)> = plan
        .nodes
        .iter()
        .enumerate()
        .map(|(i, pn)| {
            let d = depth(pn.number, &blockers, &mut memo, &mut BTreeSet::new());
            (
                d,
                std::cmp::Reverse(unlocks(pn.number)),
                pn.position,
                i,
                pn.number,
            )
        })
        .collect();
    keyed.sort();
    keyed.into_iter().map(|k| k.4).collect()
}

/// Decide o ciclo de uma execução.
pub fn decide(s: &Snapshot) -> Outcome {
    let mut out = Outcome::default();
    let now = s.now;
    let run = &s.run;
    let Some(plan) = s.plan.as_ref() else {
        out.blocked = Some("status");
        return out;
    };
    if run.status.is_terminal() {
        out.blocked = Some("status");
        return out;
    }
    let slug = |n: i64| format!("{}/{}#{n}", run.owner, run.repo);
    let in_plan: BTreeSet<i64> = plan.nodes.iter().map(|n| n.number).collect();
    let nodes: BTreeMap<i64, &EpicNode> = s.nodes.iter().map(|n| (n.number, n)).collect();
    let exhausted = s.exhausted.as_ref().filter(|e| e.resets_at > now);

    // Ciclo no grafo do plano.
    let mut graph: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for e in &plan.edges {
        graph.entry(e.number).or_default().insert(e.blocker);
    }
    out.cycle = cycle_members(&graph);

    // Merges na `wip` deste ciclo.
    let merged_now: Vec<i64> = s
        .nodes
        .iter()
        .filter(|n| n.state != EpicNodeState::Mesclada)
        .filter(|n| s.items.get(&n.number).is_some_and(|i| i.merged.is_some()))
        .map(|n| n.number)
        .collect();
    let merged = |n: i64| {
        nodes
            .get(&n)
            .is_some_and(|x| x.state == EpicNodeState::Mesclada)
            || merged_now.contains(&n)
    };
    let all_merged = !in_plan.is_empty() && in_plan.iter().all(|n| merged(*n));
    // A integração começa com tudo mesclado e nenhuma sub-issue aberta do
    // épico fora do plano (#444). Proposta sem issue é nó provisório do
    // plano, nunca mesclado.
    let integrate = all_merged && s.outside.is_empty();

    // 1. Orçamento: estacionar ou retomar a execução.
    let mut status = run.status;
    let mut resumed = false;
    if status.is_running() {
        if let Some(ex) = exhausted {
            let resume_at = ex.resets_at + RESUME_MARGIN_MS;
            out.actions.push(Action::Status {
                to: EpicRunStatus::Estacionado,
                reason: Some(ex.window.clone()),
                resume_at: Some(resume_at),
                message: format!(
                    "a janela {} da conta esgotou: a execução estacionou e retoma depois do \
                     reset",
                    ex.window
                ),
            });
            status = EpicRunStatus::Estacionado;
        }
    } else if status == EpicRunStatus::Estacionado {
        let due = run.resume_at.is_none_or(|at| now >= at);
        if due {
            if let Some(ex) = exhausted {
                let resume_at = ex.resets_at + RESUME_MARGIN_MS;
                if run.resume_at != Some(resume_at) {
                    out.actions.push(Action::Reschedule {
                        resume_at,
                        message: format!(
                            "a janela {} da conta segue esgotada: a retomada foi adiada",
                            ex.window
                        ),
                    });
                }
            } else {
                let to = back_status(integrate);
                out.actions.push(Action::Status {
                    to,
                    reason: None,
                    resume_at: None,
                    message: "a janela da conta renovou: a execução foi retomada".into(),
                });
                status = to;
                resumed = true;
            }
        }
    }
    let running = status.is_running();
    // Plano em revisão (replanejar) com nós vivos da versão anterior: o
    // fechamento deles continua.
    let closing_on = running
        || (matches!(
            status,
            EpicRunStatus::AguardandoAprovacao | EpicRunStatus::Replanejando
        ) && exhausted.is_none());
    let holding = matches!(status, EpicRunStatus::Pausado | EpicRunStatus::Estacionado);

    let timeout_ms = i64::from(s.idle_timeout_min) * 60_000;
    let mut live: BTreeSet<i64> = BTreeSet::new();
    let mut became_ready: BTreeSet<i64> = BTreeSet::new();
    let mut asked: BTreeSet<i64> = BTreeSet::new();
    let pending_for = |n: i64| s.pending.iter().any(|(x, _)| *x == Some(n));

    // 2. Nós.
    let order: Vec<i64> = plan
        .nodes
        .iter()
        .map(|n| n.number)
        .chain(
            s.nodes
                .iter()
                .map(|n| n.number)
                .filter(|n| !in_plan.contains(n)),
        )
        .collect();
    for number in order {
        let Some(node) = nodes.get(&number).copied() else {
            continue;
        };
        let item = s.items.get(&number);
        let sess = node
            .session_id
            .as_deref()
            .and_then(|id| s.sessions.get(id).map(|x| (id, x)));
        let session_live = sess.is_some_and(|(_, x)| x.state.is_live());
        let idle_since = sess.and_then(|(_, x)| {
            (x.state == SessionState::Idle)
                .then_some(x.idle_since)
                .flatten()
        });

        // Sub-issue alterada depois do plano.
        let planned_fp = plan
            .nodes
            .iter()
            .find(|n| n.number == number)
            .and_then(|n| n.fingerprint.as_deref());
        if let (Some(f), Some(g)) = (planned_fp, item.and_then(|i| i.fingerprint.as_deref())) {
            if !ct_hub_store::is_epic_fingerprint(f) {
                // Impressão congelada no formato antigo: a primeira leitura
                // regrava a nova, sem pedir decisão (#397).
                out.actions.push(Action::MigrateFingerprint {
                    number,
                    fingerprint: g.to_string(),
                    message: format!(
                        "{}: impressão digital do plano regravada no formato novo (sem \
                         comentário nem PR ligado)",
                        slug(number)
                    ),
                });
            } else if f != g
                && node.state != EpicNodeState::Mesclada
                && !s
                    .pending
                    .contains(&(Some(number), EpicDecisionOrigin::IssueAlterada))
            {
                out.actions.push(Action::Ask {
                    number: Some(number),
                    origin: EpicDecisionOrigin::IssueAlterada,
                    block: false,
                    text: format!(
                        "{} mudou depois da aprovação do plano (título, corpo, rótulos ou \
                         prioridade). Manter o plano ou replanejar?",
                        slug(number)
                    ),
                });
                asked.insert(number);
            }
        }

        // Entrada humana: o desenvolvedor assumiu a sessão.
        let human = sess.and_then(|(_, x)| x.human_input_at);
        let since = s.handback_at.get(&number).copied().unwrap_or(i64::MIN);
        let driven = matches!(
            node.state,
            EpicNodeState::EmExecucao
                | EpicNodeState::EmPr
                | EpicNodeState::Estacionada
                | EpicNodeState::Bloqueada
        );
        if human.is_some_and(|at| at > since) && driven && !merged_now.contains(&number) {
            out.actions.push(Action::Node {
                number,
                to: EpicNodeState::Assumida,
                pr: None,
                reason: None,
                message: format!(
                    "{}: o desenvolvedor digitou na sessão; o motor não a dirige até \
                     \"devolver ao motor\"",
                    slug(number)
                ),
            });
            live.insert(number);
            continue;
        }

        // Merge na `wip`.
        if merged_now.contains(&number) {
            let pr = item.and_then(|i| i.merged);
            out.actions.push(Action::Node {
                number,
                to: EpicNodeState::Mesclada,
                pr,
                reason: None,
                message: format!(
                    "{}: PR #{} mesclado na {}{}",
                    slug(number),
                    pr.unwrap_or_default(),
                    s.wip,
                    super::watch::detection_text(item.and_then(|i| i.merged_at), now)
                ),
            });
            if node.state != EpicNodeState::Assumida {
                if let Some((id, _)) = sess.filter(|_| session_live) {
                    out.actions.push(Action::End {
                        number,
                        session_id: id.to_string(),
                        message: format!(
                            "{}: a sessão foi encerrada depois do merge",
                            slug(number)
                        ),
                    });
                }
            }
            continue;
        }

        match node.state {
            EpicNodeState::Mesclada => {
                if let Some(wt) = &node.worktree {
                    if !session_live {
                        out.actions.push(Action::RemoveWorktree {
                            number,
                            worktree: wt.clone(),
                            message: format!(
                                "{}: remoção do worktree depois do merge",
                                slug(number)
                            ),
                        });
                    }
                }
            }
            // A bloqueada com sessão ou PR ainda ocupa a vaga e as áreas: a
            // sessão continua viva e o PR aberto mexe nelas (#341).
            EpicNodeState::Assumida | EpicNodeState::Bloqueada => {
                if node.state == EpicNodeState::Assumida
                    || node.session_id.is_some()
                    || node.pr.is_some()
                {
                    live.insert(number);
                }
            }
            EpicNodeState::Estacionada => {
                live.insert(number);
                if running {
                    let via = if session_live {
                        ResumeVia::Continue
                    } else {
                        ResumeVia::Resume
                    };
                    if let Some(id) = &node.session_id {
                        out.actions.push(Action::Unpark {
                            number,
                            session_id: id.clone(),
                            via,
                            message: format!("{}: a sessão foi retomada", slug(number)),
                        });
                    }
                }
            }
            EpicNodeState::EmExecucao | EpicNodeState::EmPr => {
                live.insert(number);
                if holding {
                    if idle_since.is_some() {
                        out.actions.push(Action::Node {
                            number,
                            to: EpicNodeState::Estacionada,
                            pr: None,
                            reason: None,
                            message: format!(
                                "{}: a sessão terminou o turno e estacionou",
                                slug(number)
                            ),
                        });
                    }
                    continue;
                }
                if !closing_on {
                    continue;
                }
                out.actions.extend(node_step(
                    s,
                    node,
                    item,
                    sess,
                    idle_since,
                    timeout_ms,
                    &merged_now,
                ));
            }
            EpicNodeState::Pendente | EpicNodeState::Pronta => {
                if !in_plan.contains(&number) {
                    continue;
                }
                let blockers: Vec<i64> = plan
                    .edges
                    .iter()
                    .filter(|e| e.number == number)
                    .map(|e| e.blocker)
                    .collect();
                let ready = blockers.iter().all(|b| {
                    if in_plan.contains(b) {
                        merged(*b)
                    } else {
                        s.external.get(b).copied().unwrap_or(false)
                    }
                });
                match (node.state, ready) {
                    (EpicNodeState::Pendente, true) => {
                        out.actions.push(Action::Node {
                            number,
                            to: EpicNodeState::Pronta,
                            pr: None,
                            reason: None,
                            message: format!("{}: pronta para iniciar", slug(number)),
                        });
                        became_ready.insert(number);
                    }
                    (EpicNodeState::Pronta, false) => {
                        out.actions.push(Action::Node {
                            number,
                            to: EpicNodeState::Pendente,
                            pr: None,
                            reason: None,
                            message: format!("{}: voltou a esperar um bloqueante", slug(number)),
                        });
                    }
                    (EpicNodeState::Pronta, true) => {
                        became_ready.insert(number);
                    }
                    _ => {}
                }
            }
        }
    }

    // 2b. Espera por issue fora do épico (#441): um evento por transição.
    let ext_ready = |b: i64| s.external.get(&b).copied().unwrap_or(false);
    let waits: BTreeMap<i64, Vec<i64>> = plan
        .nodes
        .iter()
        .map(|n| n.number)
        .filter(|n| {
            nodes.get(n).is_some_and(|x| {
                matches!(x.state, EpicNodeState::Pendente | EpicNodeState::Pronta)
                    && !merged_now.contains(n)
            })
        })
        .map(|n| {
            (
                n,
                ct_hub_store::external_pending(plan, n, merged, ext_ready),
            )
        })
        .filter(|(_, b)| !b.is_empty())
        .collect();
    for (n, b) in &waits {
        if !s.external_waiting.contains(n) {
            let which = b.iter().map(|x| slug(*x)).collect::<Vec<_>>().join(", ");
            out.actions.push(Action::ExternalWait {
                number: *n,
                waiting: true,
                blockers: b.clone(),
                message: format!(
                    "{}: as sub-issues do épico que ela espera estão mescladas; falta {which}, \
                     fora do épico",
                    slug(*n)
                ),
            });
        }
    }
    for n in s.external_waiting.iter().filter(|n| !waits.contains_key(n)) {
        let cited: Vec<i64> = plan
            .edges
            .iter()
            .filter(|e| e.number == *n && !in_plan.contains(&e.blocker))
            .map(|e| e.blocker)
            .collect();
        let message = if !cited.is_empty() && cited.iter().all(|b| ext_ready(*b)) {
            let which = cited
                .iter()
                .map(|x| slug(*x))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{}: {which}, fora do épico, ficou pronta", slug(*n))
        } else {
            format!("{}: não espera mais por issue fora do épico", slug(*n))
        };
        out.actions.push(Action::ExternalWait {
            number: *n,
            waiting: false,
            blockers: cited,
            message,
        });
    }

    // Propostas sem issue e sub-issues fora do plano (#444).
    proposals_step(s, plan, status, &mut out);

    // 3. Início.
    let blocked = if status == EpicRunStatus::Pausado {
        Some("paused")
    } else if status == EpicRunStatus::Estacionado {
        Some("parked")
    } else if status != EpicRunStatus::Executando {
        Some("status")
    } else if resumed {
        Some("resuming")
    } else if exhausted.is_some() {
        Some("exhausted")
    } else if !s.env_online {
        Some("env_offline")
    } else if !out.cycle.is_empty() {
        Some("cycle")
    } else {
        None
    };
    out.blocked = blocked;
    if blocked.is_none() {
        let areas = |n: i64| -> &[String] {
            plan.nodes
                .iter()
                .find(|x| x.number == n)
                .map(|x| x.areas.as_slice())
                .unwrap_or(&[])
        };
        let mut occupied: Vec<i64> = live.iter().copied().collect();
        let max = s.run.max_parallel as usize;
        let by_number: BTreeMap<i64, &ct_hub_store::EpicPlanNode> =
            plan.nodes.iter().map(|n| (n.number, n)).collect();
        for n in start_order(plan) {
            let pn = by_number[&n];
            if !became_ready.contains(&n) || pending_for(n) || asked.contains(&n) {
                continue;
            }
            if occupied.len() >= max {
                out.blocked = Some("full");
                break;
            }
            if occupied.iter().any(|o| areas_overlap(areas(n), areas(*o))) {
                continue;
            }
            let (Some(model), Some(title)) = (
                pn.model.clone(),
                s.items.get(&n).and_then(|i| i.title.clone()),
            ) else {
                continue;
            };
            out.actions.push(Action::Start {
                number: n,
                title,
                model,
                effort: pn.effort.clone(),
                message: format!(
                    "{}: sessão iniciada ({}{})",
                    slug(n),
                    pn.model.as_deref().unwrap_or_default(),
                    pn.effort
                        .as_deref()
                        .map(|e| format!(", esforço {e}"))
                        .unwrap_or_default()
                ),
            });
            occupied.push(n);
        }
    }

    // 4. Integração.
    if status == EpicRunStatus::Executando && integrate {
        out.actions.push(Action::Status {
            to: EpicRunStatus::Integrando,
            reason: None,
            resume_at: None,
            message: "todas as sub-issues foram mescladas na wip: começa a integração".into(),
        });
    } else if matches!(
        status,
        EpicRunStatus::Integrando | EpicRunStatus::AguardandoMerge
    ) && !resumed
    {
        integration_step(s, status, exhausted.is_some(), &mut out);
    }
    out
}

/// As propostas do plano ainda sem issue e as sub-issues abertas do épico
/// fora do plano (#444, veja o módulo).
fn proposals_step(s: &Snapshot, plan: &EpicPlan, status: EpicRunStatus, out: &mut Outcome) {
    let epic = format!("{}/{}#{}", s.run.owner, s.run.repo, s.run.epic);
    let failed_origin = EpicDecisionOrigin::PropostaFalhou;
    let pending: Vec<&EpicProposal> = plan.proposals.iter().filter(|p| p.is_pending()).collect();
    let asked = s.pending.contains(&(None, failed_origin));
    if pending.is_empty() && asked {
        out.actions.push(Action::Resolve {
            number: None,
            origin: failed_origin,
            message: format!("{epic}: nenhuma proposta do plano espera a issue"),
        });
    } else if !pending.is_empty() && !asked && status != EpicRunStatus::Replanejando {
        // Replanejando, o plano novo decide o destino das propostas.
        let since = plan.approved_at.unwrap_or(0).max(s.proposal_floor);
        if s.now - since >= PROPOSAL_GRACE_MS {
            out.actions.push(Action::Ask {
                number: None,
                origin: failed_origin,
                block: false,
                text: proposal_failure_text(&epic, &pending),
            });
        }
    }
    let origin = EpicDecisionOrigin::IssueForaDoPlano;
    if status == EpicRunStatus::Executando {
        for n in &s.outside {
            if !s.pending.contains(&(Some(*n), origin)) {
                out.actions.push(Action::Ask {
                    number: Some(*n),
                    origin,
                    block: false,
                    text: outside_plan_text(&format!("{}/{}#{n}", s.run.owner, s.run.repo)),
                });
            }
        }
    }
    let stale: BTreeSet<i64> = s
        .pending
        .iter()
        .filter(|(_, o)| *o == origin)
        .filter_map(|(n, _)| *n)
        .filter(|n| !s.outside.contains(n))
        .collect();
    for n in stale {
        out.actions.push(Action::Resolve {
            number: Some(n),
            origin,
            message: format!(
                "{}/{}#{n}: fechada ou já no plano; o pedido de sub-issue fora do plano foi \
                 encerrado",
                s.run.owner, s.run.repo
            ),
        });
    }
}

/// A integração do épico (veja o módulo).
fn integration_step(s: &Snapshot, status: EpicRunStatus, exhausted: bool, out: &mut Outcome) {
    let now = s.now;
    let i = &s.integration;
    let epic = format!("{}/{}#{}", s.run.owner, s.run.repo, s.run.epic);
    let sess_id = s.run.integration_session.clone();
    let status_to = |to: EpicRunStatus, message: String| Action::Status {
        to,
        reason: None,
        resume_at: None,
        message,
    };
    if let Some(pr) = i.merged {
        if status == EpicRunStatus::Integrando {
            out.actions.push(status_to(
                EpicRunStatus::AguardandoMerge,
                format!("{epic}: PR #{pr} do épico aberto"),
            ));
        }
        // A sessão de integração termina antes (#396): o `concluido` vem
        // depois do `integration_ended`, no ciclo seguinte, também com a
        // sessão já parada.
        if let Some(id) = sess_id {
            out.actions.push(Action::EndIntegration {
                session_id: id,
                message: format!(
                    "{epic}: PR #{pr} do épico mesclado; a sessão de integração foi encerrada"
                ),
            });
            return;
        }
        out.actions.push(status_to(
            EpicRunStatus::Concluido,
            format!("{epic}: o PR #{pr} do épico foi mesclado; execução concluída"),
        ));
        return;
    }
    // Sessão de integração parada sem avisar (#400): o mesmo pedido das
    // sub-issues, da execução inteira.
    if let Some(x) = i.session.as_ref().filter(|x| {
        x.state.is_live()
            && !s
                .pending
                .contains(&(None, EpicDecisionOrigin::SemProgresso))
    }) {
        if let Some(text) = run_session_stall(
            now,
            x,
            &format!("{epic} (sessão de integração)"),
            s.stall_floor,
            i.open.is_none(),
            None,
        ) {
            out.actions.push(Action::Ask {
                number: None,
                origin: EpicDecisionOrigin::SemProgresso,
                block: false,
                text,
            });
        }
    }
    if let Some(c) = &i.open {
        if status == EpicRunStatus::Integrando {
            out.actions.push(status_to(
                EpicRunStatus::AguardandoMerge,
                format!(
                    "{epic}: PR #{} do épico aberto; aguardando o merge do desenvolvedor",
                    c.pr.number
                ),
            ));
        }
        // CI e review voltam à sessão; o merge é humano.
        let (Some(id), Some(x)) = (sess_id, i.session.as_ref()) else {
            return;
        };
        let Some(since) = x.idle_since.filter(|_| x.state == SessionState::Idle) else {
            return;
        };
        if exhausted {
            return;
        }
        match close_decision(&CloseInput {
            now,
            max_ci_attempts: s.max_ci_attempts,
            idle_timeout_min: s.idle_timeout_min,
            idle_since: since,
            closing: c,
            slug: &epic,
            texts: EPIC_TEXTS,
        }) {
            CloseStep::Send {
                kind: SendKind::Feedback(_),
                close,
                text,
                message,
            } => out.actions.push(Action::IntegrationSend {
                session_id: id,
                close,
                text,
                message,
            }),
            CloseStep::Track(close) => out.actions.push(Action::Track {
                number: s.run.epic,
                close,
            }),
            CloseStep::Block {
                reason,
                status_reason,
                ..
            } => {
                let green = c
                    .checks
                    .as_ref()
                    .is_some_and(|k| k.state == ct_ledger::ChecksState::Success);
                let origin = if reason == BLOCK_ATTEMPTS {
                    EpicDecisionOrigin::CiEsgotado
                } else {
                    EpicDecisionOrigin::SemProgresso
                };
                // Verde e sem pendência: é a vez do desenvolvedor mesclar.
                if (origin == EpicDecisionOrigin::SemProgresso && green)
                    || s.pending.contains(&(None, origin))
                {
                    return;
                }
                let why = status_reason
                    .strip_prefix("piloto automático: ")
                    .unwrap_or(&status_reason);
                out.actions.push(Action::Ask {
                    number: None,
                    origin,
                    block: false,
                    text: format!("{epic} (PR do épico): {why}. Assumir ou replanejar?"),
                });
            }
            // Merge: nunca pedido.
            _ => {}
        }
        return;
    }
    if status == EpicRunStatus::AguardandoMerge {
        out.actions.push(status_to(
            EpicRunStatus::Integrando,
            format!("{epic}: o PR do épico foi fechado sem merge; a integração recomeça"),
        ));
    }
    match (&sess_id, &i.session) {
        (Some(_), Some(x)) if x.state.is_live() => {}
        (Some(_), None) if now - s.run.updated_at < START_GRACE_MS => {}
        (Some(_), _) => out.actions.push(Action::ClearIntegration {
            message: format!(
                "{epic}: a sessão de integração terminou sem abrir o PR; o hub inicia outra"
            ),
        }),
        (None, _) => {
            if s.env_online && !exhausted {
                out.actions.push(Action::StartIntegration {
                    message: format!("{epic}: sessão de integração iniciada"),
                });
            }
        }
    }
}

/// Um nó com sessão (`em_execucao` ou `em_pr`) na execução que roda: PR
/// aberto, rebase, fechamento e falta de progresso.
fn node_step(
    s: &Snapshot,
    node: &EpicNode,
    item: Option<&ItemSnap>,
    sess: Option<(&str, &SessionSnap)>,
    idle_since: Option<i64>,
    timeout_ms: i64,
    merged_now: &[i64],
) -> Vec<Action> {
    let now = s.now;
    let number = node.number;
    let slug = format!("{}/{}#{number}", s.run.owner, s.run.repo);
    let mut out = Vec::new();
    let open = item.and_then(|i| i.open.as_ref());
    let session_live = sess.is_some_and(|(_, x)| x.state.is_live());

    // Sessão interrompida (ambiente reiniciado, processo derrubado): retoma
    // pela própria conversa, sem pedir decisão, até o limite (#341). Com o
    // ambiente fora do ar, espera.
    if let Some((id, x)) = sess {
        if x.state == SessionState::Interrupted {
            if !s.env_online {
                return out;
            }
            let n = s.revivals.get(&number).copied().unwrap_or(0);
            if n < REVIVE_MAX_PER_HOUR {
                out.push(Action::Revive {
                    number,
                    session_id: id.to_string(),
                    message: format!(
                        "{slug}: a sessão foi interrompida (ambiente reiniciado ou processo \
                         derrubado); retomada {} de {REVIVE_MAX_PER_HOUR} na hora",
                        n + 1
                    ),
                });
                return out;
            }
        }
    }
    // Sessão sumida (ou que não apareceu depois do início).
    if !session_live {
        let known = sess.is_some();
        let due = known || now - node.updated_at >= START_GRACE_MS;
        if due
            && !s
                .pending
                .contains(&(Some(number), EpicDecisionOrigin::SemProgresso))
        {
            out.push(Action::Ask {
                number: Some(number),
                origin: EpicDecisionOrigin::SemProgresso,
                block: true,
                text: format!(
                    "{slug}: a sessão da sub-issue {} (sem PR mesclado). Assumir, reiniciar a \
                     sessão ou replanejar?",
                    if known {
                        "terminou"
                    } else {
                        "não apareceu depois do início"
                    }
                ),
            });
        }
        return out;
    }
    let (session_id, x) = sess.expect("viva");

    // Parada esperando o humano (pedido de permissão, pergunta do agente): o
    // motor não tem como responder, e a sessão segue `running` (#341).
    if let Some((at, message)) = &x.waiting {
        let answered = x.human_input_at.is_some_and(|h| h >= *at);
        if !answered
            && now - at >= WAITING_HUMAN_MS
            && !s
                .pending
                .contains(&(Some(number), EpicDecisionOrigin::SemProgresso))
        {
            let what = if message.is_empty() {
                "pediu uma resposta".to_string()
            } else {
                format!("pediu uma resposta (\"{message}\")")
            };
            out.push(Action::Ask {
                number: Some(number),
                origin: EpicDecisionOrigin::SemProgresso,
                block: true,
                text: format!(
                    "{slug}: a sessão {what} e está parada esperando você. Assuma para responder \
                     no terminal (depois devolva ao motor), reinicie a sessão ou replaneje."
                ),
            });
            return out;
        }
    }

    // O texto do motor (correção, merge, rebase) não chegou ao agente: a
    // sessão segue ociosa, sem trabalhar desde o envio (um diálogo do próprio
    // Claude Code na tela, por exemplo) (#341).
    if let Some(sent) = open.and_then(|c| c.state.last_sent_at) {
        let took =
            x.running_at.is_some_and(|r| r >= sent) || x.human_input_at.is_some_and(|h| h >= sent);
        if x.state == SessionState::Idle
            && !took
            && now - sent >= WAITING_HUMAN_MS
            && !s
                .pending
                .contains(&(Some(number), EpicDecisionOrigin::SemProgresso))
        {
            out.push(Action::Ask {
                number: Some(number),
                origin: EpicDecisionOrigin::SemProgresso,
                block: true,
                text: format!(
                    "{slug}: o motor enviou um pedido à sessão e ela não reagiu (segue ociosa \
                     desde o envio). Algo na tela pode estar segurando o texto, como um diálogo \
                     do Claude Code. Assuma para ver e fechar o que estiver na tela, depois \
                     devolva ao motor (o pedido de merge sai de novo), reinicie a sessão ou \
                     replaneje."
                ),
            });
            return out;
        }
    }

    // PR aberto na `wip`.
    let Some(c) = open else {
        if node.state == EpicNodeState::EmPr {
            out.push(Action::Node {
                number,
                to: EpicNodeState::EmExecucao,
                pr: None,
                reason: Some("PR fechado sem merge".into()),
                message: format!("{slug}: o PR foi fechado sem merge"),
            });
            return out;
        }
        if let Some(since) = idle_since {
            if timeout_ms > 0 && now - since >= timeout_ms {
                let min = timeout_ms / 60_000;
                out.push(Action::Ask {
                    number: Some(number),
                    origin: EpicDecisionOrigin::SemProgresso,
                    block: true,
                    text: format!(
                        "{slug}: a sessão está ociosa há mais de {min} min sem abrir PR na {}. \
                         Assumir, reiniciar a sessão ou replanejar?",
                        s.wip
                    ),
                });
            }
        }
        return out;
    };
    if node.state == EpicNodeState::EmExecucao {
        out.push(Action::Node {
            number,
            to: EpicNodeState::EmPr,
            pr: Some(c.pr.number),
            reason: None,
            message: format!("{slug}: PR #{} aberto na {}", c.pr.number, s.wip),
        });
    }
    let head = c.pr.head_sha.clone();

    // Rebase.
    if let Some(rh) = &node.rebase_head {
        if head.as_deref() != Some(rh.as_str()) {
            out.push(Action::RebaseDone { number });
        } else if node.rebase_at.is_none() {
            if idle_since.is_some() {
                out.push(Action::Rebase {
                    number,
                    session_id: Some(session_id.to_string()),
                    head: rh.clone(),
                    text: rebase_text(c.pr.number, &s.wip, merged_now),
                    message: format!(
                        "{slug}: o pedido de rebase do PR #{} foi enviado",
                        c.pr.number
                    ),
                });
            }
            return out;
        } else {
            let sent = node.rebase_at.unwrap_or(now);
            if let Some(since) = idle_since {
                if timeout_ms > 0 && now - since.max(sent) >= timeout_ms {
                    out.push(Action::Ask {
                        number: Some(number),
                        origin: EpicDecisionOrigin::ConflitoRebase,
                        block: true,
                        text: format!(
                            "{slug}: o rebase do PR #{} na {} foi pedido e o PR não mudou \
                             (head {}). Assumir ou replanejar?",
                            c.pr.number,
                            s.wip,
                            short(rh)
                        ),
                    });
                }
            }
            return out;
        }
    } else if !merged_now.is_empty() {
        if let Some(h) = head.clone() {
            let send = idle_since.is_some();
            out.push(Action::Rebase {
                number,
                session_id: send.then(|| session_id.to_string()),
                head: h,
                text: rebase_text(c.pr.number, &s.wip, merged_now),
                message: format!(
                    "{slug}: rebase do PR #{} na {} {}",
                    c.pr.number,
                    s.wip,
                    if send {
                        "pedido à sessão"
                    } else {
                        "pendente (sessão ocupada)"
                    }
                ),
            });
            return out;
        }
    }

    // Fechamento (#184), com a sessão ociosa.
    let Some(since) = idle_since else {
        return out;
    };
    let step = close_decision(&CloseInput {
        now,
        max_ci_attempts: s.max_ci_attempts,
        idle_timeout_min: s.idle_timeout_min,
        idle_since: since,
        closing: c,
        slug: &slug,
        texts: EPIC_TEXTS,
    });
    match step {
        CloseStep::Wait => {}
        CloseStep::Track(close) => out.push(Action::Track { number, close }),
        CloseStep::Send {
            kind,
            close,
            text,
            message,
        } => out.push(Action::Send {
            number,
            session_id: session_id.to_string(),
            kind,
            close,
            text,
            message,
        }),
        CloseStep::Block {
            reason,
            status_reason,
            ..
        } => {
            let origin = if reason == BLOCK_ATTEMPTS {
                EpicDecisionOrigin::CiEsgotado
            } else {
                EpicDecisionOrigin::SemProgresso
            };
            let options = if origin == EpicDecisionOrigin::CiEsgotado {
                "Assumir, dar mais tentativas ou replanejar?"
            } else {
                "Assumir, reiniciar a sessão ou replanejar?"
            };
            let why = status_reason
                .strip_prefix("piloto automático: ")
                .unwrap_or(&status_reason);
            out.push(Action::Ask {
                number: Some(number),
                origin,
                block: true,
                text: format!("{slug}: {why}. {options}"),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests;
