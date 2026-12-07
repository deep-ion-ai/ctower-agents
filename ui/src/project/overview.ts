// Regras das ações da Visão geral do projeto (#19): quais sinais de saúde
// são do projeto, em que ambiente o "Buscar issues agora" roda e como o
// resultado vira uma linha. Funções puras, testadas em overview.test.ts;
// os cartões ficam em OverviewCards.tsx.
import type { ProjectSync, SyncState } from "../protocol/gen";
import type { HealthSignal, HubHealth, HubProjectSync } from "../protocol/hub-gen";
import { plural } from "../shell/summary";
import { ago } from "../util/time";
import { syncFailures } from "./sync-health";
import type { Clone } from "./clones";

const same = (a: string | null | undefined, b: string) => !!a && a.toLowerCase() === b.toLowerCase();

const RANK = { critico: 0, aviso: 1, info: 2 } as const;

/**
 * Sinais de aviso e críticos do projeto `owner/repo` (críticos primeiro). O
 * hub calcula os sinais do portfólio inteiro (`hub.health.get` não filtra
 * por projeto) e marca cada um com `owner`/`repo`: o corte é aqui, sem
 * diferenciar caixa (o endereço pode vir com outra caixa que a do hub). Os
 * informativos ficam fora, como na Visão geral do Hub: só o que pede ação.
 * Sinal sem projeto (`ambiente_mudo`) nunca entra.
 */
export function projectSignals(h: HubHealth | null, owner: string, repo: string): HealthSignal[] {
  return (h?.signals ?? [])
    .filter((s) => s.severity !== "info" && same(s.owner, owner) && same(s.repo, repo))
    .sort((a, b) => RANK[a.severity] - RANK[b.severity]);
}

/** Onde roda o `sync.now` do projeto: o ambiente e o id do projeto no ambiente. */
export interface SyncTarget {
  env: string;
  name: string;
  projectId: number;
}

/** Ambientes do "Buscar issues agora"; sem nenhum, `reason` diz por quê. */
export interface SyncPlan {
  targets: SyncTarget[];
  reason: string | null;
}

/**
 * Em que ambientes o "Buscar issues agora" do projeto roda (#19).
 *
 * `sync.now` do ambiente aceita `project_id` (o id local do projeto, não o
 * do hub) e sincroniza só ele, pelo jira-cli se o projeto é Jira, senão pelo
 * GitHub; o canal reverso da web recusa `sync.now`. O botão chama
 * `sync.now` com o `project_id` de cada clone (e, na visão do hub de um
 * projeto GitHub, também o `hub.projects.sync`, #422):
 *
 * - projeto Jira (`jira` informado): só no ambiente de sync, o único que
 *   alcança o Jira e alimenta o espelho do hub; sem ele escolhido ou
 *   conectado, nada roda e `reason` diz o que falta;
 * - GitHub (e a visão local, hub fora): em cada ambiente conectado com o
 *   projeto (`clones`), quase sempre um só.
 */
export function syncPlan(clones: Clone[], jira: { env: string | null; name: string | null } | null): SyncPlan {
  const target = (c: Clone): SyncTarget => ({ env: c.env, name: c.name, projectId: c.project.id });
  if (jira) {
    if (!jira.name) {
      return { targets: [], reason: "Projeto sem ambiente de sync: escolha um em Configurações › Repositório e rastreador." };
    }
    const c = jira.env ? clones.find((x) => x.env === jira.env) : undefined;
    return c
      ? { targets: [target(c)], reason: null }
      : { targets: [], reason: `O ambiente de sync ${jira.name} não está conectado com este projeto.` };
  }
  if (clones.length === 0) return { targets: [], reason: "Nenhum ambiente conectado tem este projeto." };
  return { targets: clones.map(target), reason: null };
}

/** Resposta de `sync.now` de um ambiente, ou o erro da chamada. */
export type SyncOutcome = { name: string; result: ProjectSync[] } | { name: string; error: string };

/**
 * O que aconteceu com a árvore do hub (#422), de onde sai a visão do hub:
 *
 * - `result`/`error`: projeto GitHub, resposta do `hub.projects.sync`;
 * - `old`: projeto GitHub num hub sem esse método (só o ciclo periódico);
 * - `env`: projeto Jira, pelo envio do ambiente de sync (`hub_sent`).
 *
 * `null` = visão local, que não depende do hub.
 */
export type HubOutcome = { result: HubProjectSync } | { error: string } | "old" | "env" | null;

/** Avisos de quando a árvore só atualiza depois (hub ou ambiente anteriores à #422). */
export const HUB_NEXT_CYCLE = "A árvore atualiza no próximo ciclo do hub.";
export const HUB_NEXT_SEND = "A árvore atualiza no próximo envio do ambiente ao hub.";

/**
 * Feedback do "Buscar issues agora" em uma linha: o total buscado nos
 * ambientes que deram certo e o erro de cada um que falhou (na chamada ou
 * no `ProjectSync.error`, quando o rastreador recusou). `change` é "PR"
 * ou "MR", pela forja do projeto. Na visão do hub, só diz "Sincronizado"
 * com o hub atualizado; senão, "Buscado", com a falha dele (#422).
 */
export function syncFeedback(
  outcomes: SyncOutcome[],
  change: string,
  hub: HubOutcome = null,
): { text: string; error: boolean } {
  const okNames: string[] = [];
  const errors: string[] = [];
  let issues = 0;
  let prs = 0;
  let moves = 0;
  const add = (r: Pick<ProjectSync, "issues" | "prs" | "status_changes">) => {
    issues += r.issues;
    prs += r.prs;
    moves += r.status_changes;
  };
  const notSent: string[] = [];
  let unknownSend = false;
  for (const o of outcomes) {
    if ("error" in o) {
      errors.push(`${o.name}: ${o.error}`);
      continue;
    }
    const failed = o.result.filter((r) => !r.ok);
    if (failed.length > 0) {
      errors.push(`${o.name}: ${failed.map((r) => r.error ?? "falhou").join("; ")}`);
      continue;
    }
    okNames.push(o.name);
    for (const r of o.result) {
      add(r);
      if (r.hub_sent === false) notSent.push(r.hub_error ?? "envio falhou");
      else if (r.hub_sent === undefined) unknownSend = true;
    }
  }
  let stale = hub === "env" && notSent.length > 0;
  if (hub && typeof hub === "object") {
    const error = "error" in hub ? hub.error : hub.result.ok ? null : (hub.result.error ?? "falhou");
    if (error !== null) {
      stale = true;
      errors.push(`hub: ${error}`);
    } else if ("result" in hub) {
      // O hub e os ambientes leem o mesmo repositório: o total dele só conta sem o de nenhum ambiente.
      if (okNames.length === 0) add(hub.result);
      okNames.push("hub");
    }
  }
  const parts: string[] = [];
  if (okNames.length > 0) {
    const what = [
      plural(issues, "issue", "issues"),
      plural(prs, change, `${change}s`),
      ...(moves > 0 ? [plural(moves, "mudança de status", "mudanças de status")] : []),
    ].join(", ");
    parts.push(`${stale ? "Buscado" : "Sincronizado"} por ${okNames.join(", ")}: ${what}.`);
  }
  if (okNames.length > 0 && hub === "old") parts.push(HUB_NEXT_CYCLE);
  if (okNames.length > 0 && hub === "env" && !stale && unknownSend) parts.push(HUB_NEXT_SEND);
  // Na visão local a árvore já é a do ambiente: o envio pendente não é falha do pedido.
  if (notSent.length > 0) parts.push(`O hub ainda não recebeu: ${[...new Set(notSent)].join("; ")}.`);
  if (errors.length > 0) parts.push(`Falhou em ${errors.join(" · ")}`);
  return { text: parts.join(" "), error: errors.length > 0 || stale };
}

export { SYNC_FAIL_ALERT, syncAlert, syncFailures } from "./sync-health";

const pad = (n: number) => String(n).padStart(2, "0");

/** "14:03" se for hoje; senão "28/10 14:03" (fuso local). */
export function clockText(ts: number, now: number): string {
  const d = new Date(ts);
  const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  return d.toDateString() === new Date(now).toDateString() ? hm : `${pad(d.getDate())}/${pad(d.getMonth() + 1)} ${hm}`;
}

/**
 * O estado de sync que vale para o projeto entre os que a UI conhece (o do
 * hub e o de cada ambiente com o projeto): o que falha há mais rodadas; sem
 * falha, o de sucesso mais recente. `null` = nenhum dado.
 */
export function pickSync(states: (SyncState | null | undefined)[]): SyncState | null {
  const all = states.filter((s): s is SyncState => !!s);
  if (all.length === 0) return null;
  return all.reduce((best, s) => {
    const fb = syncFailures(best);
    const fs = syncFailures(s);
    if (fs !== fb) return fs > fb ? s : best;
    return (s.last_ok_at ?? 0) > (best.last_ok_at ?? 0) ? s : best;
  });
}

/**
 * O sync do projeto em uma linha, para o cartão "Buscar issues" e o
 * cabeçalho (#90): "Sync falhando desde 14:03: <erro>" quando a última
 * rodada falhou (`failures` > 0), senão "Último sync: há 5 min". `null` =
 * sem dado (nada a mostrar).
 */
export function syncStatusLine(
  s: SyncState | null | undefined,
  now: number,
): { text: string; failing: boolean; error: string | null } | null {
  if (!s) return null;
  const n = syncFailures(s);
  if (n > 0) {
    const since = clockText(s.failing_since ?? s.last_attempt_at, now);
    const runs = n > 1 ? ` (${plural(n, "rodada", "rodadas")})` : "";
    return { text: `Sync falhando desde ${since}${runs}`, failing: true, error: s.last_error };
  }
  if (s.last_ok_at === null) return null;
  return { text: `Último sync: ${ago(s.last_ok_at, now)}`, failing: false, error: null };
}
