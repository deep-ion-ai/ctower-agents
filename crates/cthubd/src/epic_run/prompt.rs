//! O prompt da sessão de plano da execução de épico (#299): o hub monta e
//! manda pronto no `session.start_project` com `epic_plan`.

use ct_core::{CLAUDE_EFFORTS, CLAUDE_MODELS};

/// Modelo padrão da sessão de plano: forte, porque o plano decide o modelo
/// das demais.
pub const PLAN_MODEL_DEFAULT: &str = "opus";
/// Esforço padrão da sessão de plano.
pub const PLAN_EFFORT_DEFAULT: &str = "high";

/// Uma sub-issue do épico no espelho do hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanIssue {
    pub number: i64,
    pub title: String,
    /// `open` ou `closed`.
    pub state: String,
}

/// O que o prompt da sessão de plano mostra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanVars {
    pub owner: String,
    pub repo: String,
    /// Referência do épico (`owner/repo#n` ou a chave).
    pub epic_ref: String,
    pub epic_title: String,
    /// Branch de integração do épico.
    pub wip: String,
    pub issues: Vec<PlanIssue>,
    /// Arestas corrigidas à mão pelo desenvolvedor: (issue, bloqueante,
    /// removida).
    pub manual: Vec<(i64, i64, bool)>,
    /// Replanejamento (#300): o plano em vigor, o estado dos nós e o motivo.
    pub replan: Option<ReplanVars>,
}

/// O que a sessão de replanejamento recebe além do planejamento (#300).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplanVars {
    /// Versão do plano em vigor.
    pub version: i64,
    /// Cada nó: número, estado e modelo.
    pub nodes: Vec<(i64, String, Option<String>)>,
    /// Por que replanejar (o pedido do desenvolvedor ou o bloqueio).
    pub reason: String,
}

/// O prompt inicial da sessão de plano.
pub fn plan_prompt(v: &PlanVars) -> String {
    let issues = if v.issues.is_empty() {
        "(nenhuma no espelho)".to_string()
    } else {
        v.issues
            .iter()
            .map(|i| {
                let closed = if i.state == "closed" {
                    " (fechada)"
                } else {
                    ""
                };
                format!("- #{} {}{closed}", i.number, i.title)
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let manual = if v.manual.is_empty() {
        "(nenhuma)".to_string()
    } else {
        v.manual
            .iter()
            .map(|(n, b, removed)| {
                if *removed {
                    format!("- #{n} NÃO depende de #{b} (removida pelo desenvolvedor)")
                } else {
                    format!("- #{n} depende de #{b}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let replan = match &v.replan {
        None => String::new(),
        Some(r) => {
            let nodes = r
                .nodes
                .iter()
                .map(|(n, state, model)| match model {
                    Some(m) => format!("- #{n}: {state} ({m})"),
                    None => format!("- #{n}: {state}"),
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "\n\nREPLANEJAMENTO: a versão v{} do plano está em execução. Estado de cada \
sub-issue:\n{nodes}\nMotivo do replanejamento: {}\nAs mescladas não voltam: deixe-as no plano \
como estão. As em andamento continuam enquanto o novo plano não é aprovado; mude-as só se o \
motivo pedir. Grave o plano inteiro de novo (todas as sub-issues abertas, não só as que \
mudaram).",
                r.version,
                if r.reason.trim().is_empty() {
                    "(não informado)"
                } else {
                    r.reason.trim()
                }
            )
        }
    };
    format!(
        "Sessão de plano do Control Tower para o épico {epic} ({title}) do repositório \
{owner}/{repo}.{replan}

Seu trabalho é só planejar: não altere arquivos, não crie branches, issues nem PRs. Leia o \
épico, as sub-issues e o código do repositório o quanto precisar para decidir.

Sub-issues do épico:
{issues}

Dependências já corrigidas à mão pelo desenvolvedor (valem sobre as suas):
{manual}

Para cada sub-issue aberta, decida:
- quais issues precisam estar mescladas na {wip} antes dela (blocked_by), com uma \
justificativa curta;
- o modelo do agente ({models}) e o esforço ({efforts}): use o mais barato que resolve com \
segurança, e um forte só onde o risco ou o tamanho pedem;
- as áreas do repositório que ela altera, como caminhos ou globs relativos à raiz (ex.: \
crates/ct-core/, ui/src/**/*.tsx). Sub-issues com áreas sobrepostas não rodam ao mesmo \
tempo, então seja específico;
- a ordem sugerida de execução e uma justificativa curta.
Se faltar uma sub-issue ou uma delas for grande demais, proponha em proposals (kind nova ou \
dividir): não crie a issue. Cada proposta entra no plano como as outras sub-issues, então \
informe tudo: title e body da issue, model e effort, areas, blocked_by (cada um com number, \
para uma issue que já existe, ou proposal, para outra proposta pelo índice em proposals, \
0 = a primeira), blocks (as sub-issues do plano que esperam por ela, como num pré-requisito \
que faltava), position (a posição na ordem, na escala de nodes: 0 = antes da primeira) e \
reason. Na aprovação, o hub cria a issue e a põe no plano com esses dados.
Para dividir, deixe a original em nodes e informe from em cada parte. Na aprovação, a \
original sai do plano e quem dependia dela passa a depender de todas as partes; com \
keep_original: true (igual em todas as partes), ela fica, para o que sobrar dela rodar \
depois das partes. As partes não herdam os bloqueantes da original: informe os de cada uma.

Grave o plano com a ferramenta epic_set_plan (uma entrada em nodes por sub-issue aberta, \
na ordem sugerida, mais um resumo em summary). Se o hub recusar (ciclo de dependências, \
sub-issue fora do épico), corrija e grave de novo.

Depois de gravar, não encerre a sessão: fique à disposição do desenvolvedor enquanto ele \
revisa o plano. Ele pode perguntar aqui por que você escolheu uma ordem ou um modelo, ou \
pedir um ajuste; para ajustar, grave o plano inteiro de novo com epic_set_plan, e cada \
gravação vira uma versão nova para aprovar. O desenvolvedor aprova (o hub encerra esta \
sessão) ou pede outro plano (o pedido chega aqui).",
        epic = v.epic_ref,
        title = v.epic_title,
        owner = v.owner,
        repo = v.repo,
        wip = v.wip,
        models = CLAUDE_MODELS.join(", "),
        efforts = CLAUDE_EFFORTS.join(", "),
    )
}

/// Tamanho máximo do motivo no pedido de outro plano: o `session.continue`
/// aceita até 16 KB.
const REPLAN_REASON_MAX_CHARS: usize = 4_000;

/// O pedido de outro plano mandado à sessão de plano viva (#442), pelo
/// `session.continue`. `reason` = o que o desenvolvedor escreveu (vazio =
/// não informado). Numa linha só: o `session.continue` escreve no PTY sem
/// bracketed paste, e a quebra de linha enviaria o texto pela metade.
pub fn replan_request(epic_ref: &str, reason: &str) -> String {
    let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let reason = if reason.is_empty() {
        "(não informado)".to_string()
    } else {
        reason.chars().take(REPLAN_REASON_MAX_CHARS).collect()
    };
    format!(
        "Control Tower: o desenvolvedor pediu outro plano para o épico {epic_ref}. Motivo: \
{reason}. Refaça o plano levando o pedido em conta e grave-o inteiro de novo com \
epic_set_plan (todas as sub-issues abertas, não só as que mudaram): a gravação vira uma \
versão nova para aprovar. Depois de gravar, continue à disposição, sem encerrar a sessão."
    )
}

/// O que o prompt da sessão de integração mostra (#302).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationVars {
    pub owner: String,
    pub repo: String,
    pub epic_ref: String,
    pub epic_title: String,
    pub wip: String,
    pub base: String,
    /// Referências das sub-issues mescladas (`owner/repo#n` ou a chave).
    pub merged: Vec<String>,
    /// Liga a linha que fecha cada item: `Closes #n` no GitHub, a chave no
    /// Jira.
    pub closes: Vec<String>,
    /// O plano aprovado pediu o `/code-review`.
    pub code_review: bool,
}

/// A linha que fecha o item `n` no merge: `Closes #n` (o GitHub só fecha
/// com Closes, Fixes ou Resolves) ou a chave do Jira.
pub fn closes_line(item_ref: &str, n: i64) -> String {
    if item_ref.contains('#') {
        format!("Closes #{n}")
    } else {
        item_ref.to_string()
    }
}

/// O corpo do PR do épico: um resumo e uma linha que fecha cada sub-issue e
/// o épico.
pub fn integration_pr_body(v: &IntegrationVars) -> String {
    format!(
        "Integração do épico {epic} ({title}): {n} sub-issue(s) mescladas na {wip}.\n\n{closes}\n",
        epic = v.epic_ref,
        title = v.epic_title,
        n = v.merged.len(),
        wip = v.wip,
        closes = v.closes.join("\n"),
    )
}

/// O prompt da sessão de integração.
pub fn integration_prompt(v: &IntegrationVars) -> String {
    let review = if v.code_review {
        "3. Rode o /code-review sobre o conjunto da {wip} e corrija o que for real (commit e push \
na {wip})."
            .replace("{wip}", &v.wip)
    } else {
        "3. Não rode o /code-review: o plano aprovado não pediu.".to_string()
    };
    format!(
        "Sessão de integração do Control Tower para o épico {epic} ({title}) do repositório \
{owner}/{repo}. Todas as sub-issues ({merged}) já estão mescladas na {wip}, que é a branch \
desta sessão.

1. Valide a {wip}: build e testes do projeto, como o CI roda.
2. Revise o conjunto das mudanças do épico (coerência entre as sub-issues, documentação). \
Corrija o que precisar com commits na {wip} e push.
{review}
4. Abra o PR da {wip} para {base} com exatamente este corpo (grave num arquivo e use \
`gh pr create --base {base} --head {wip} --body-file <arquivo>`):

{body}
As linhas Closes fecham as sub-issues e o épico no merge: não troque por outra palavra. Não \
mescle o PR: o merge do épico é do desenvolvedor. Depois de abrir, o hub acompanha o CI e \
devolve as falhas para você corrigir.",
        epic = v.epic_ref,
        title = v.epic_title,
        owner = v.owner,
        repo = v.repo,
        merged = v.merged.join(", "),
        wip = v.wip,
        base = v.base,
        body = integration_pr_body(v),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(issues: Vec<PlanIssue>, manual: Vec<(i64, i64, bool)>) -> PlanVars {
        PlanVars {
            owner: "acme".into(),
            repo: "acme-web".into(),
            epic_ref: "acme/acme-web#10".into(),
            epic_title: "Login novo".into(),
            wip: "wip/10-login-novo".into(),
            issues,
            manual,
            replan: None,
        }
    }

    #[test]
    fn prompt_traz_as_sub_issues_as_correcoes_e_a_ferramenta() {
        let issue = |n: i64, t: &str, s: &str| PlanIssue {
            number: n,
            title: t.into(),
            state: s.into(),
        };
        let p = plan_prompt(&vars(
            vec![issue(11, "Tela", "open"), issue(12, "API", "closed")],
            vec![(11, 12, false), (13, 11, true)],
        ));
        for s in [
            "acme/acme-web#10 (Login novo)",
            "- #11 Tela\n",
            "- #12 API (fechada)",
            "- #11 depende de #12",
            "- #13 NÃO depende de #11",
            "epic_set_plan",
            "wip/10-login-novo",
            "opus",
        ] {
            assert!(p.contains(s), "{s}\n{p}");
        }
        let vazio = plan_prompt(&vars(vec![], vec![]));
        assert!(vazio.contains("(nenhuma no espelho)") && vazio.contains("(nenhuma)"));
    }

    /// #444: a proposta leva os campos de um nó, e a divisão diz o que
    /// acontece com a original.
    #[test]
    fn prompt_pede_a_proposta_completa() {
        let p = plan_prompt(&vars(vec![], vec![]));
        for s in [
            "model e effort",
            "blocked_by (cada um com number",
            "proposal, para outra proposta pelo índice",
            "blocks (as sub-issues do plano que esperam",
            "position (a posição na ordem",
            "deixe a original em nodes e informe from",
            "keep_original: true",
            "As partes não herdam os bloqueantes",
        ] {
            assert!(p.contains(s), "{s}\n{p}");
        }
    }

    /// #442: depois de gravar, a sessão fica à disposição em vez de encerrar.
    #[test]
    fn prompt_pede_para_ficar_a_disposicao_depois_de_gravar() {
        let p = plan_prompt(&vars(vec![], vec![]));
        assert!(p.contains("não encerre a sessão"), "{p}");
        assert!(p.contains("versão nova"), "{p}");
        assert!(!p.contains("e encerre"), "{p}");
    }

    #[test]
    fn pedido_de_outro_plano_traz_o_motivo() {
        let r = replan_request("acme/acme-web#10", "  junte a 11\ne a 12 ");
        assert!(!r.contains('\n'), "{r}");
        for s in [
            "acme/acme-web#10",
            "Motivo: junte a 11 e a 12.",
            "epic_set_plan",
            "sem encerrar",
        ] {
            assert!(r.contains(s), "{s}\n{r}");
        }
        assert!(replan_request("x", " ").contains("Motivo: (não informado)"));
        let longo = replan_request("x", &"a".repeat(20_000));
        assert!(longo.len() < 16 * 1024, "{}", longo.len());
    }

    fn integ(code_review: bool) -> IntegrationVars {
        IntegrationVars {
            owner: "acme".into(),
            repo: "acme-web".into(),
            epic_ref: "acme/acme-web#10".into(),
            epic_title: "Login novo".into(),
            wip: "wip/10-login-novo".into(),
            base: "develop".into(),
            merged: vec!["acme/acme-web#11".into(), "acme/acme-web#12".into()],
            closes: vec![
                closes_line("acme/acme-web#11", 11),
                closes_line("acme/acme-web#12", 12),
                closes_line("acme/acme-web#10", 10),
            ],
            code_review,
        }
    }

    #[test]
    fn corpo_do_pr_fecha_as_sub_issues_e_o_epico() {
        let b = integration_pr_body(&integ(false));
        for l in ["Closes #11", "Closes #12", "Closes #10"] {
            assert!(b.lines().any(|x| x == l), "{l}\n{b}");
        }
        assert!(!b.contains("Fecha"));
        assert_eq!(closes_line("ACME-11", 11), "ACME-11");
    }

    #[test]
    fn code_review_so_quando_o_plano_pede() {
        let on = integration_prompt(&integ(true));
        assert!(on.contains("Rode o /code-review"), "{on}");
        let off = integration_prompt(&integ(false));
        assert!(off.contains("Não rode o /code-review"), "{off}");
        assert!(!off.contains("Rode o /code-review"));
        for s in [
            "--base develop --head wip/10-login-novo",
            "Closes #10",
            "Não mescle",
        ] {
            assert!(off.contains(s), "{s}");
        }
    }

    #[test]
    fn replanejamento_traz_o_plano_em_vigor_e_o_motivo() {
        let mut v = vars(vec![], vec![]);
        v.replan = Some(ReplanVars {
            version: 2,
            nodes: vec![
                (11, "mesclada".into(), Some("haiku".into())),
                (12, "bloqueada".into(), None),
            ],
            reason: "falta a migração".into(),
        });
        let p = plan_prompt(&v);
        for s in [
            "REPLANEJAMENTO: a versão v2",
            "- #11: mesclada (haiku)",
            "- #12: bloqueada",
            "Motivo do replanejamento: falta a migração",
            "As mescladas não voltam",
        ] {
            assert!(p.contains(s), "{s}\n{p}");
        }
        assert!(!plan_prompt(&vars(vec![], vec![])).contains("REPLANEJAMENTO"));
    }
}
