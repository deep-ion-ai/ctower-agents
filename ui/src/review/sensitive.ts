// Aviso de caminhos sensíveis no PR do item (#127): os PRs que alteram a
// lista do projeto, do espelho do hub (`hub.prs.sensitive`), e quais listas
// a pessoa já abriu nesta execução. Sem abrir a lista, o PR não é marcado
// como revisado.
import { useCallback, useEffect, useRef, useState } from "react";
import type { SensitivePr } from "../protocol/hub-gen";
import { useTower } from "../state/tower";
import { versionNewer } from "../util/version";

/** Protocolo do hub com `sensitive_paths` e `hub.prs.sensitive`. */
export const SENSITIVE_PROTOCOL = "1.37";

const opened = new Set<string>();
const subs = new Set<() => void>();

// Push novo (ou arquivo a mais) é outra lista: precisa ser aberta de novo.
export const listKey = (s: SensitivePr) =>
  JSON.stringify([s.owner, s.repo, s.pr_number, s.head_sha, s.truncated, s.files]).toLowerCase();

/** O PR tem lista a abrir (o só pendente de leitura ainda não tem). */
export const hasList = (s: SensitivePr) => s.files.length > 0 || s.truncated;

/** Falta abrir a lista deste PR antes de marcá-lo como revisado. */
export const mustOpen = (s: SensitivePr) => hasList(s) && !opened.has(listKey(s));

export function noteOpened(s: SensitivePr): void {
  if (!mustOpen(s)) return;
  opened.add(listKey(s));
  for (const f of subs) f();
}

/** Só para testes: esquece as listas abertas. */
export function resetSensitive(): void {
  opened.clear();
}

const sameRepo = (s: SensitivePr, owner: string, repo: string) =>
  s.owner.toLowerCase() === owner.toLowerCase() && s.repo.toLowerCase() === repo.toLowerCase();

/** O aviso do PR `pr`. */
export const sensitiveOfPr = (list: readonly SensitivePr[], owner: string, repo: string, pr: number) =>
  list.filter((s) => sameRepo(s, owner, repo) && s.pr_number === pr);

/** Os avisos da issue: os dos PRs abertos; sem nenhum, os dos encerrados. */
export function sensitiveOfIssue(list: readonly SensitivePr[], owner: string, repo: string, issue: number) {
  const all = list.filter((s) => sameRepo(s, owner, repo) && s.issue === issue);
  const open = all.filter((s) => s.open);
  return open.length > 0 ? open : all;
}

/**
 * Os PRs com aviso, relidos quando o sync do hub avisa. `check` relê na
 * hora e recusa o PR cuja lista ainda não foi aberta: é a conferência antes
 * de marcar como revisado. Hub fora do ar ou anterior ao 1.37: sem avisos, e
 * nada é recusado.
 */
export function useSensitivePrs(): {
  list: SensitivePr[];
  check: (owner: string, repo: string, pr: number) => Promise<void>;
} {
  const { api, hub } = useTower();
  const protocol = hub.info?.protocol;
  const on = hub.up && !!protocol && !versionNewer(SENSITIVE_PROTOCOL, protocol);
  const [list, setList] = useState<SensitivePr[]>([]);
  const [, render] = useState(0);
  const seq = useRef(0);

  const load = useCallback(async () => {
    const id = ++seq.current;
    const r = await api.hubCall<SensitivePr[]>("hub.prs.sensitive");
    if (id === seq.current) setList(r);
    return r;
  }, [api]);

  useEffect(() => {
    const cb = () => render((n) => n + 1);
    subs.add(cb);
    return () => void subs.delete(cb);
  }, []);

  useEffect(() => {
    if (!on) {
      seq.current++;
      setList([]);
      return;
    }
    // A falha aqui não esconde nada: o `check` relê antes de marcar.
    const read = () => void load().catch(() => {});
    read();
    return api.onHubPush((e) => {
      if (e.event === "hub.control_room.changed") read();
    });
  }, [api, on, load]);

  const check = useCallback(
    async (owner: string, repo: string, pr: number) => {
      if (!on) return;
      if (sensitiveOfPr(await load(), owner, repo, pr).some(mustOpen))
        throw new Error(`O PR #${pr} altera caminhos sensíveis: abra a lista do aviso antes de marcar como revisado.`);
    },
    [on, load],
  );

  return { list, check };
}
