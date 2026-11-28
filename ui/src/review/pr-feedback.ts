// Checks e threads de review do PR de um item (#131, épico #136), lidos do
// espelho do hub (`hub.workitem.pr_feedback`), e a seleção das threads que
// vão no envio ao agente (#132). Tudo aqui é puro ou estado de memória: o
// log do job (`hub.workitem.check_log`) nunca é gravado.
import { useCallback, useEffect, useState } from "react";
import type { ChecksState, PrCheck, PrChecks, ReviewThread } from "../protocol/hub-gen";

/** Protocolo do hub com `checks` no `pr_feedback`, na web, e o `check_log` (#131). */
export const PR_FEEDBACK_PROTOCOL = "1.30";

/** Protocolo do hub que busca o log de um job do pipeline do MR do GitLab, pelo ambiente de sync (#134). */
export const GITLAB_LOG_PROTOCOL = "1.31";

/** Situação de um check, como no Rust (`PrCheck::state`). */
export function checkState(c: Pick<PrCheck, "conclusion">): ChecksState {
  switch (c.conclusion) {
    case null:
    case "stale":
      return "pending";
    case "success":
    case "neutral":
    case "skipped":
      return "success";
    default:
      return "failure";
  }
}

export const CHECK_TEXT: Record<ChecksState, string> = {
  success: "passou",
  failure: "falhou",
  pending: "em andamento",
};

export const CHECK_TONE: Record<ChecksState, "done" | "error" | "running"> = {
  success: "done",
  failure: "error",
  pending: "running",
};

/** "3 checks, 1 falhou" (a mesma ideia do `PrChecksSummary` do Rust). */
export function checksText(c: Pick<PrChecks, "checks">): string {
  const total = c.checks.length;
  if (total === 0) return "sem checks";
  const states = c.checks.map(checkState);
  const failed = states.filter((s) => s === "failure").length;
  const pending = states.filter((s) => s === "pending").length;
  const n = `${total} ${total === 1 ? "check" : "checks"}`;
  if (failed > 0) return `${n}, ${failed} ${failed === 1 ? "falhou" : "falharam"}`;
  if (pending > 0) return `${n}, ${pending} em andamento`;
  return total === 1 ? `${n}, passou` : `${n}, todos passaram`;
}

/** Falhos primeiro, depois em andamento e os que passaram; dentro, a ordem do espelho. */
export function sortChecks(checks: readonly PrCheck[]): PrCheck[] {
  const rank: Record<ChecksState, number> = { failure: 0, pending: 1, success: 2 };
  return checks
    .map((c, i) => ({ c, i }))
    .sort((a, b) => rank[checkState(a.c)] - rank[checkState(b.c)] || a.i - b.i)
    .map((x) => x.c);
}

export interface ThreadGroup {
  path: string;
  threads: ReviewThread[];
}

/** Threads agrupadas por arquivo (em ordem alfabética), cada grupo pela linha (arquivo inteiro antes). */
export function groupThreads(threads: readonly ReviewThread[]): ThreadGroup[] {
  const by = new Map<string, ReviewThread[]>();
  for (const t of threads) {
    const l = by.get(t.path) ?? [];
    l.push(t);
    by.set(t.path, l);
  }
  return [...by.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([path, l]) => ({
      path,
      threads: [...l].sort((a, b) => (a.line ?? -1) - (b.line ?? -1) || a.created_at - b.created_at),
    }));
}

// Seleção das threads para o envio ao agente, por item, lembrada entre as
// abas e entre o cartão Revisões e a tela da issue. Só guarda o que a pessoa
// mudou: o padrão é marcada, menos a de autor externo.
const picks = new Map<string, Map<string, boolean>>();
const subs = new Set<() => void>();

export const feedbackKey = (owner: string, repo: string, number: number) =>
  `${owner.toLowerCase()}/${repo.toLowerCase()}#${number}`;

/** A thread entra no envio por padrão? As externas não (épico #136). */
export const defaultPicked = (t: Pick<ReviewThread, "external">) => !t.external;

/** A thread `t` do item `key` está marcada para o envio. */
export function isPicked(key: string, t: Pick<ReviewThread, "id" | "external">): boolean {
  return picks.get(key)?.get(t.id) ?? defaultPicked(t);
}

/** As threads marcadas para o envio, na ordem dada (para o "Enviar ao agente", #132). */
export function pickedThreads<T extends Pick<ReviewThread, "id" | "external">>(key: string, threads: readonly T[]): T[] {
  return threads.filter((t) => isPicked(key, t));
}

export function setPicked(key: string, id: string, picked: boolean): void {
  const m = picks.get(key) ?? new Map<string, boolean>();
  m.set(id, picked);
  picks.set(key, m);
  for (const s of subs) s();
}

/** Seleção do item `key`; quem lê re-renderiza quando ela muda em qualquer lugar. */
export function useThreadPicks(key: string): {
  picked: (t: Pick<ReviewThread, "id" | "external">) => boolean;
  set: (id: string, picked: boolean) => void;
} {
  const [, render] = useState(0);
  useEffect(() => {
    const cb = () => render((n) => n + 1);
    subs.add(cb);
    return () => void subs.delete(cb);
  }, []);
  const picked = useCallback((t: Pick<ReviewThread, "id" | "external">) => isPicked(key, t), [key]);
  const set = useCallback((id: string, v: boolean) => setPicked(key, id, v), [key]);
  return { picked, set };
}

/** Só para testes: esquece as seleções. */
export function resetPicks(): void {
  picks.clear();
}
