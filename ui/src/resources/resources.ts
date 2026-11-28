// Recursos da máquina (épico #376): regras puras que a seção Recursos do
// ambiente (#381) e as visões do hub (#382) dividem. Testadas em
// resources.test.ts.
import { errorKind, toApiError } from "../api/errors";
import type { MemoryInfo, SessionResources, Volume, VolumeRole } from "../protocol/gen";

/** Tom de uma barra: os mesmos nomes da gravidade dos sinais de saúde. */
export type ResourceTone = "ok" | "aviso" | "critico";

/**
 * Limiares do tom (os de `[health]` do `cthubd`, #380). No disco vale o que
 * disparar primeiro, o percentual ou o absoluto.
 */
export interface ResourceThresholds {
  /** Livre abaixo disto (% do total): aviso. */
  disk_free_pct: number;
  /** Livre abaixo disto (GB): aviso. */
  disk_free_gb: number;
  disk_free_critical_pct: number;
  disk_free_critical_gb: number;
  /** Usada a partir disto (% do total): aviso. */
  memory_used_pct: number;
  memory_used_critical_pct: number;
}

/** Padrões dos limiares, enquanto o hub não expõe os dele. */
export const DEFAULT_RESOURCE_THRESHOLDS: ResourceThresholds = {
  disk_free_pct: 15,
  disk_free_gb: 20,
  disk_free_critical_pct: 5,
  disk_free_critical_gb: 5,
  memory_used_pct: 90,
  memory_used_critical_pct: 97,
};

/** Intervalo de leitura do `env.resources` com a seção visível. */
export const RESOURCES_POLL_MS = 5_000;

const GB = 1024 ** 3;

/** `part` em % de `total` (0 com total zerado). */
export const pctOf = (part: number, total: number): number => (total > 0 ? (part / total) * 100 : 0);

/** Tom do volume pelo espaço livre. */
export function diskTone(v: Pick<Volume, "total" | "free">, t: ResourceThresholds = DEFAULT_RESOURCE_THRESHOLDS): ResourceTone {
  if (v.total <= 0) return "ok";
  const pct = pctOf(v.free, v.total);
  const gb = v.free / GB;
  if (pct < t.disk_free_critical_pct || gb < t.disk_free_critical_gb) return "critico";
  if (pct < t.disk_free_pct || gb < t.disk_free_gb) return "aviso";
  return "ok";
}

/** Tom da memória pela usada em relação ao total. */
export function memoryTone(m: Pick<MemoryInfo, "total" | "used">, t: ResourceThresholds = DEFAULT_RESOURCE_THRESHOLDS): ResourceTone {
  if (m.total <= 0) return "ok";
  const pct = pctOf(m.used, m.total);
  if (pct >= t.memory_used_critical_pct) return "critico";
  if (pct >= t.memory_used_pct) return "aviso";
  return "ok";
}

export const TONE_TEXT: Record<ResourceTone, string> = { ok: "", aviso: "aviso", critico: "crítico" };

export const ROLE_LABEL: Record<VolumeRole, string> = {
  worktrees: "worktrees",
  config: "config",
  docs: "docs",
  // Pasta de dados do hub, com o `hub.db` (#379).
  data: "dados",
  root: "raiz",
};

/** Número em pt-BR com `digits` casas ("0,52"). */
export const num = (v: number, digits = 1): string => v.toFixed(digits).replace(".", ",");

/** Percentual para pessoas: "42%", com uma casa abaixo de 10 ("3,5%"). */
export const pctText = (p: number): string => `${p < 10 && p > 0 ? num(p, 1) : Math.round(p)}%`;

/** Uptime em texto: "3 d 4 h", "5 h 12 min", "8 min". */
export function uptimeText(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  const d = Math.floor(s / 86_400);
  const h = Math.floor((s % 86_400) / 3_600);
  const m = Math.floor((s % 3_600) / 60);
  if (d > 0) return h ? `${d} d ${h} h` : `${d} d`;
  if (h > 0) return m ? `${h} h ${m} min` : `${h} h`;
  return `${m} min`;
}

/** Issue da sessão: "#378" no GitHub, a chave como veio no Jira ("ACME-123"). */
export const issueText = (issue: string): string => (/^\d+$/.test(issue) ? `#${issue}` : issue);

/** Sessões pela memória, da maior para a menor; as sem leitura no fim. */
export function sortByMemory(rows: SessionResources[]): SessionResources[] {
  return [...rows].sort((a, b) => (b.usage?.memory ?? -1) - (a.usage?.memory ?? -1));
}

/** Por que a leitura falhou, para a tela escolher a mensagem. */
export type ResourcesProblem = { kind: "outdated" } | { kind: "offline" } | { kind: "error"; message: string };

/**
 * Método desconhecido (daemon anterior ao `env.resources`, ou fora da lista
 * do canal de um hub antigo): desatualizado. Ambiente sem canal: offline.
 */
export function resourcesProblem(e: unknown): ResourcesProblem {
  const kind = errorKind(e);
  if (kind === "method_not_found") return { kind: "outdated" };
  if (kind === "offline") return { kind: "offline" };
  return { kind: "error", message: toApiError(e).message };
}
