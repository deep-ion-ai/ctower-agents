// Execução de épico (#304, épico #295): funções puras do painel. Ondas do
// plano pelo grafo de dependências, sobreposição de áreas (o mesmo critério
// do motor, `ct_core::area_overlaps`), textos de estado e das opções de
// decisão. Testadas em epicRun.test.ts.
import type {
  EpicDecisionOrigin,
  EpicExternalBlocker,
  EpicNode,
  EpicNodeState,
  EpicPlan,
  EpicProposal,
  EpicRun,
  EpicRunStatus,
  HubAssignment,
  HubEnv,
} from "../protocol/hub-gen";

/** Protocolo do hub com a execução de épico (`hub.epic_run.*`). */
export const EPIC_RUN_PROTOCOL = "1.26";

/**
 * Os ambientes em que dá para disparar a execução do épico (#400): com o
 * projeto atribuído e online. A versão não se filtra aqui: `HubEnv.protocol`
 * guarda o protocolo de sync do handshake, de outra numeração que a do RPC
 * do plano (#416). O hub confere o RPC pelo `env.info` em
 * `hub.epic_run.start` e recusa o desatualizado, com a mensagem dele.
 */
export function runnableEnvs(envs: HubEnv[], assignments: Pick<HubAssignment, "env_id">[]): HubEnv[] {
  const assigned = new Set(assignments.map((a) => a.env_id));
  return envs.filter((e) => assigned.has(e.env_id) && e.online);
}

export const RUN_STATUS_TEXT: Record<EpicRunStatus, string> = {
  planejando: "Planejando",
  aguardando_aprovacao: "Plano aguardando sua aprovação",
  executando: "Executando",
  pausado: "Pausado por você",
  estacionado: "Estacionado · janela da conta esgotada",
  replanejando: "Replanejando",
  integrando: "Integrando",
  aguardando_merge: "Aguardando o seu merge",
  concluido: "Concluído",
  cancelado: "Cancelado",
};

/** Âmbar só para o que pede o desenvolvedor. */
export type Tone = "attention" | "running" | "done" | "idle" | "error";

export function runTone(s: EpicRunStatus): Tone {
  switch (s) {
    case "aguardando_aprovacao":
    case "aguardando_merge":
      return "attention";
    case "concluido":
      return "done";
    case "cancelado":
      return "error";
    case "pausado":
    case "estacionado":
      return "idle";
    default:
      return "running";
  }
}

export const NODE_STATE_TEXT: Record<EpicNodeState, string> = {
  pendente: "Pendente",
  pronta: "Pronta",
  em_execucao: "Rodando",
  em_pr: "PR aberto",
  mesclada: "Mesclada na wip",
  assumida: "Assumida por você",
  estacionada: "Estacionada",
  bloqueada: "Pede decisão",
};

export function nodeTone(s: EpicNodeState): Tone | "assumed" {
  switch (s) {
    case "mesclada":
      return "done";
    case "em_execucao":
    case "em_pr":
      return "running";
    case "assumida":
      return "assumed";
    case "bloqueada":
      return "attention";
    default:
      return "idle";
  }
}

/** O motor está na fase de execução das sub-issues. */
export const isExecuting = (s: EpicRunStatus) =>
  s === "executando" || s === "pausado" || s === "estacionado" || s === "replanejando";
/** A fase da integração. */
export const isIntegrating = (s: EpicRunStatus) =>
  s === "integrando" || s === "aguardando_merge" || s === "concluido";
/** Pode pausar, interromper e cancelar. */
export const isActive = (s: EpicRunStatus) => s !== "concluido" && s !== "cancelado";

/** "sonnet · medium" / "sonnet" / "sem modelo". */
export function agentText(model: string | null | undefined, effort: string | null | undefined): string {
  if (!model) return "sem modelo";
  return effort ? `${model} · ${effort}` : model;
}

/**
 * A proposta de um nó provisório do plano (#444): até a issue existir, a
 * proposta `i` aparece no plano com o número `-(i + 1)`. `null` = número de
 * issue.
 */
export function proposalOf(plan: Pick<EpicPlan, "proposals">, n: number): EpicProposal | null {
  return n < 0 ? (plan.proposals[-n - 1] ?? null) : null;
}

/** Como citar um nó do plano: `#12` ou, provisório, o título da proposta entre aspas. */
export function nodeRef(plan: Pick<EpicPlan, "proposals">, n: number): string {
  const p = proposalOf(plan, n);
  if (p) return `"${p.title}"`;
  return n < 0 ? `proposta ${-n}` : `#${n}`;
}

/** O selo da proposta no card: "nova" ou "divide #12". */
export function proposalTag(p: Pick<EpicProposal, "kind" | "from">): string {
  return p.kind === "dividir" && p.from !== null ? `divide #${p.from}` : "nova";
}

/** O que acontece com a original na divisão (#444), para a lista de propostas. */
export function splitText(p: Pick<EpicProposal, "kind" | "from" | "keep_original">): string | null {
  if (p.kind !== "dividir" || p.from === null) return null;
  return p.keep_original
    ? `a #${p.from} fica no plano, depois das partes`
    : `a #${p.from} sai do plano; quem dependia dela espera as partes`;
}

/** A linha de estado do nó provisório na execução (#444): criando a issue ou a falha. */
export function proposalLine(p: Pick<EpicProposal, "error">): string {
  return p.error ? `A criação da issue falhou: ${p.error}` : "Criando a issue no rastreador";
}

/** Os bloqueantes de cada nó no plano. */
export function blockersOf(plan: EpicPlan): Map<number, number[]> {
  const m = new Map<number, number[]>();
  for (const e of plan.edges) {
    const l = m.get(e.number) ?? [];
    l.push(e.blocker);
    m.set(e.number, l);
  }
  for (const l of m.values()) l.sort((a, b) => a - b);
  return m;
}

/**
 * Quantas sub-issues do plano cada nó destrava (descendentes no grafo de
 * bloqueio, sem contar ele mesmo): o segundo critério da ordem de início do
 * motor (#398).
 */
export function unlocks(plan: EpicPlan): Map<number, number> {
  const inPlan = new Set(plan.nodes.map((n) => n.number));
  const dependents = new Map<number, number[]>();
  for (const e of plan.edges) {
    if (!inPlan.has(e.number) || !inPlan.has(e.blocker) || e.number === e.blocker) continue;
    const l = dependents.get(e.blocker) ?? [];
    l.push(e.number);
    dependents.set(e.blocker, l);
  }
  const out = new Map<number, number>();
  for (const { number: n } of plan.nodes) {
    const seen = new Set<number>();
    const stack = [n];
    while (stack.length) {
      const x = stack.pop()!;
      for (const d of dependents.get(x) ?? []) {
        if (d !== n && !seen.has(d)) {
          seen.add(d);
          stack.push(d);
        }
      }
    }
    out.set(n, seen.size);
  }
  return out;
}

/**
 * Todas as sub-issues têm área em comum duas a duas: o motor roda uma por
 * vez, qualquer que seja o paralelismo escolhido (#398).
 */
export function serialOnly(plan: EpicPlan): boolean {
  const n = plan.nodes.length;
  if (n < 2) return false;
  const over = overlaps(plan);
  return plan.nodes.every((x) => (over.get(x.number)?.with.length ?? 0) === n - 1);
}

/**
 * Ondas do plano: onda 1 = sem bloqueante dentro do plano; cada nó fica uma
 * onda depois do bloqueante mais tardio. Bloqueante fora do plano não conta
 * (o motor espera o merge dele na base). Ciclo: os nós dele ficam numa onda
 * final, para a tela não sumir com eles. Dentro da onda, a ordem prevista
 * de início do motor (#398): primeiro a que destrava mais sub-issues,
 * depois a posição no plano.
 */
export function waves(plan: EpicPlan): number[][] {
  const order = plan.nodes.map((n) => n.number);
  const inPlan = new Set(order);
  const blockers = blockersOf(plan);
  const level = new Map<number, number>();
  const visiting = new Set<number>();
  const CYCLE = -1;
  const depth = (n: number): number => {
    const known = level.get(n);
    if (known !== undefined) return known;
    if (visiting.has(n)) return CYCLE;
    visiting.add(n);
    let d = 0;
    for (const b of blockers.get(n) ?? []) {
      if (!inPlan.has(b)) continue;
      const bd = depth(b);
      if (bd === CYCLE) {
        d = CYCLE;
        break;
      }
      d = Math.max(d, bd + 1);
    }
    visiting.delete(n);
    level.set(n, d);
    return d;
  };
  for (const n of order) depth(n);
  const max = Math.max(0, ...[...level.values()]);
  const out: number[][] = Array.from({ length: max + 1 }, () => []);
  const cyc: number[] = [];
  for (const n of order) {
    const d = level.get(n) ?? 0;
    if (d === CYCLE) cyc.push(n);
    else out[d].push(n);
  }
  const un = unlocks(plan);
  const pos = new Map(plan.nodes.map((n, i) => [n.number, [n.position, i] as const]));
  const byStart = (a: number, b: number) => {
    const [pa, ia] = pos.get(a)!;
    const [pb, ib] = pos.get(b)!;
    return (un.get(b) ?? 0) - (un.get(a) ?? 0) || pa - pb || ia - ib;
  };
  const res = out.filter((w) => w.length > 0).map((w) => w.sort(byStart));
  if (cyc.length) res.push(cyc);
  return res;
}

const GLOB = /[*?[{]/;

function literalPrefix(a: string): [string, boolean] {
  const i = a.search(GLOB);
  return i < 0 ? [a, false] : [a.slice(0, i), true];
}

function pathContains(a: string, b: string): boolean {
  const x = a.replace(/\/+$/, "");
  const y = b.replace(/\/+$/, "");
  return x === "" || x === y || (y.startsWith(x) && y[x.length] === "/");
}

/** Duas áreas podem tocar o mesmo arquivo (o critério do motor, conservador com glob). */
export function areaOverlaps(a: string, b: string): boolean {
  const [pa, ga] = literalPrefix(a);
  const [pb, gb] = literalPrefix(b);
  if (!ga && !gb) return pathContains(a, b) || pathContains(b, a);
  if (ga && !gb) return b.startsWith(pa) || pathContains(b, pa);
  if (!ga && gb) return a.startsWith(pb) || pathContains(a, pb);
  return pa.startsWith(pb) || pb.startsWith(pa);
}

/** As áreas de cada nó que se sobrepõem às de outro, e com quem. */
export function overlaps(plan: EpicPlan): Map<number, { with: number[]; areas: Set<string> }> {
  const out = new Map<number, { with: number[]; areas: Set<string> }>();
  const ns = plan.nodes;
  for (let i = 0; i < ns.length; i++) {
    for (let j = i + 1; j < ns.length; j++) {
      const a = ns[i];
      const b = ns[j];
      for (const x of a.areas) {
        for (const y of b.areas) {
          if (!areaOverlaps(x, y)) continue;
          for (const [n, o, area] of [
            [a.number, b.number, x],
            [b.number, a.number, y],
          ] as const) {
            const cur = out.get(n) ?? { with: [], areas: new Set<string>() };
            if (!cur.with.includes(o)) cur.with.push(o);
            cur.areas.add(area);
            out.set(n, cur);
          }
        }
      }
    }
  }
  for (const v of out.values()) v.with.sort((a, b) => a - b);
  return out;
}

/** Pares de sub-issues que o motor serializa por área sobreposta. */
export function overlapPairs(plan: EpicPlan): number {
  let n = 0;
  for (const v of overlaps(plan).values()) n += v.with.length;
  return n / 2;
}

export const ORIGIN_TEXT: Record<EpicDecisionOrigin, string> = {
  plano_errado: "a sessão informou que o plano está errado",
  ci_esgotado: "o CI falhou depois das tentativas de correção",
  sem_progresso: "a sessão parou sem progresso",
  conflito_rebase: "o rebase na wip não andou",
  issue_alterada: "a sub-issue mudou depois do plano",
  plano_falhou: "a sessão de plano não gravou o plano",
  wip_conflito: "a wip do épico conflita com a base",
  proposta_falhou: "uma proposta do plano ficou sem a issue",
  issue_fora_do_plano: "sub-issue aberta do épico fora do plano",
};

/** Texto e explicação de cada resposta. */
export const OPTION_TEXT: Record<string, { label: string; hint: string }> = {
  replanejar: {
    label: "Replanejar",
    hint: "Nova sessão de plano; o plano volta para sua aprovação. As sub-issues vivas fora da mudança continuam.",
  },
  aguardar: {
    label: "Aguardar",
    hint: "A sub-issue espera a issue que você indicar (bloqueante manual); sem indicar, fica parada.",
  },
  assumir: { label: "Assumir", hint: "Você entra na sessão; o motor não manda nada até você devolver." },
  mais_tentativas: { label: "Mais tentativas", hint: "Zera as tentativas de correção do CI e volta a acompanhar o PR." },
  reiniciar: {
    label: "Reiniciar a sessão",
    hint: "Encerra a sessão atual e o motor inicia outra (a sub-issue, o plano ou a integração recomeça).",
  },
  manter: { label: "Manter o plano", hint: "Aceita a mudança da sub-issue e segue com o plano aprovado." },
  tentar_de_novo: {
    label: "Tentar de novo",
    hint: "Abre outra sessão de plano. Corrija antes o motivo; para desistir, cancele a execução.",
  },
  conferir_de_novo: {
    label: "Conferir de novo",
    hint: "Traga a base para a wip resolvendo o conflito; o motor confere a branch outra vez antes do plano.",
  },
  seguir: {
    label: "Seguir assim",
    hint: "O plano e as sub-issues saem da wip atrás da base; a sessão de integração resolve o conflito no fim.",
  },
  incluir: {
    label: "Incluir (replanejar)",
    hint: "Nova sessão de plano, que inclui a sub-issue; o plano volta para sua aprovação.",
  },
  ignorar: { label: "Ignorar", hint: "Segue sem ela." },
  fechar: {
    label: "Fechar a issue",
    hint: "O hub fecha a sub-issue no GitHub como não planejada; a integração deixa de esperar por ela.",
  },
};

/** Texto e explicação de uma resposta que muda conforme o pedido (#444). */
const ORIGIN_OPTION_TEXT: Partial<Record<`${EpicDecisionOrigin}:${string}`, { label: string; hint: string }>> = {
  "proposta_falhou:tentar_de_novo": {
    label: "Tentar de novo",
    hint: "O hub cria de novo as issues que faltam e as põe no plano. Corrija antes o motivo (permissão, token).",
  },
  "proposta_falhou:ignorar": {
    label: "Ignorar",
    hint: "Segue sem as propostas que falharam: elas saem do plano, e o que dependia delas deixa de esperar.",
  },
  "issue_fora_do_plano:ignorar": {
    label: "Ignorar nesta execução",
    hint: "A sub-issue fica aberta, fora do plano, e a integração não espera por ela.",
  },
};

/** Texto e explicação da resposta `option` ao pedido de `origin`. */
export function optionText(origin: EpicDecisionOrigin, option: string): { label: string; hint: string } {
  return ORIGIN_OPTION_TEXT[`${origin}:${option}`] ?? OPTION_TEXT[option] ?? { label: option, hint: "" };
}

/** Sub-issues mescladas / total no plano. */
export function mergedCount(nodes: EpicNode[]): [number, number] {
  return [nodes.filter((n) => n.state === "mesclada").length, nodes.length];
}

/**
 * As linhas que o PR do épico leva no corpo: uma por sub-issue mesclada, a
 * da original dividida que saiu do plano (#444: as partes entregam o escopo
 * dela) e a do épico.
 */
export function closesLines(
  run: Pick<EpicRun, "epic">,
  nodes: EpicNode[],
  plan?: Pick<EpicPlan, "nodes" | "proposals"> | null,
): string[] {
  const merged = nodes.filter((n) => n.state === "mesclada").map((n) => n.number);
  // A original dividida fecha só com todas as partes criadas (#444).
  const parts = (plan?.proposals ?? []).filter((p) => p.kind === "dividir" && !p.keep_original && p.from !== null);
  const divided = parts
    .map((p) => p.from as number)
    .filter((f) => parts.every((p) => p.from !== f || p.issue !== null))
    .filter((f) => !merged.includes(f) && !plan!.nodes.some((n) => n.number === f));
  return [
    ...merged.sort((a, b) => a - b).map((n) => `Closes #${n}`),
    ...[...new Set(divided)].sort((a, b) => a - b).map((n) => `Closes #${n}`),
    `Closes #${run.epic}`,
  ];
}

/** "14:05" no fuso local. */
export const clock = (ms: number) =>
  new Date(ms).toLocaleTimeString("pt-BR", { hour: "2-digit", minute: "2-digit" });

/**
 * O ambiente da execução como o hub o vê: o motor só inicia, envia e retoma
 * sessões com o canal aberto. `since`: último contato, fora do ar.
 */
export function envStatusOf(
  env: Pick<HubEnv, "name" | "online" | "last_seen_at"> | undefined,
  envId: string,
): { name: string; known: boolean; online: boolean; text: string; tone: Tone; since: number | null } {
  if (!env) return { name: envId, known: false, online: false, text: "Desconhecido no hub", tone: "error", since: null };
  if (env.online) return { name: env.name, known: true, online: true, text: "Conectado", tone: "running", since: null };
  return { name: env.name, known: true, online: false, text: "Fora do ar", tone: "error", since: env.last_seen_at };
}

const LIVE: EpicNodeState[] = ["em_execucao", "em_pr", "assumida", "estacionada"];

/**
 * A sub-issue ocupa uma vaga e as áreas dela, pela regra do motor: viva, ou
 * bloqueada ainda com sessão ou PR (a sessão segue viva, o PR mexe nas
 * áreas).
 */
export function occupies(n: Pick<EpicNode, "state" | "session_id" | "pr">): boolean {
  return LIVE.includes(n.state) || (n.state === "bloqueada" && (n.session_id !== null || n.pr !== null));
}

/**
 * Por que a sub-issue pronta ainda não começou, pela regra do motor: áreas
 * em comum com uma sub-issue viva (não rodam juntas) ou o paralelismo
 * cheio. `null` = nada a esperar (começa no próximo ciclo).
 */
export function readyWait(plan: EpicPlan, nodes: EpicNode[], number: number, maxParallel: number): string | null {
  const live = nodes.filter(occupies).map((n) => n.number);
  const shared = (overlaps(plan).get(number)?.with ?? []).filter((n) => live.includes(n));
  if (shared.length > 0) return `aguarda ${shared.map((n) => `#${n}`).join(", ")} (áreas em comum)`;
  if (live.length >= maxParallel) return "aguarda vaga no paralelismo";
  return null;
}

/** Nome do projeto da execução no cadastro do hub; sem ele, `owner/repo`. */
export function projectNameOf(
  projects: { project: { gh_owner: string; gh_repo: string; name: string } }[],
  run: Pick<EpicRun, "owner" | "repo">,
): string {
  const p = projects.find((x) => x.project.gh_owner === run.owner && x.project.gh_repo === run.repo)?.project;
  return p?.name || `${run.owner}/${run.repo}`;
}

/** O estado de um bloqueante fora do épico (#441), para a pessoa. */
export const EXTERNAL_STATE_TEXT: Record<EpicExternalBlocker["state"], string> = {
  ready: "pronta",
  pending: "aberta",
  unknown: "fora do espelho do hub",
};

/**
 * O que um nó do plano ainda espera (#441): os bloqueantes do épico que
 * faltam mesclar (`internal`) e os de fora dele que ainda não estão prontos
 * (`external`). Bloqueante de fora sem a descrição do hub (hub anterior à
 * #441) fica em `internal`, como antes: só o número.
 */
export function nodeWaits(
  plan: EpicPlan,
  nodes: readonly EpicNode[],
  external: readonly EpicExternalBlocker[],
  number: number,
): { internal: number[]; external: EpicExternalBlocker[] } {
  const inPlan = new Set(plan.nodes.map((n) => n.number));
  const merged = new Set(nodes.filter((n) => n.state === "mesclada").map((n) => n.number));
  const info = new Map(external.map((b) => [b.number, b]));
  const deps = blockersOf(plan).get(number) ?? [];
  const internal: number[] = [];
  const out: EpicExternalBlocker[] = [];
  for (const d of deps) {
    if (inPlan.has(d)) {
      if (!merged.has(d)) internal.push(d);
      continue;
    }
    const b = info.get(d);
    if (!b) internal.push(d);
    else if (b.state !== "ready") out.push(b);
  }
  return { internal, external: out };
}

/** "#4 (épico #20), aberta": o bloqueante fora do épico numa linha. */
export function externalText(b: EpicExternalBlocker): string {
  const epic = b.parent !== null ? ` (épico #${b.parent})` : "";
  return `#${b.number}${epic}, ${EXTERNAL_STATE_TEXT[b.state]}`;
}
