// Visão geral da Manutenção (#339): uma linha por ambiente, juntando o que a
// UI sabe de cada um (conexão, `env.info.update`) com o que o hub sabe
// (`hub.envs.list`: limpeza e último envio, também de ambientes que esta UI
// não conecta). Funções puras, testadas em overviewRows.test.ts; a tela e o selo
// da barra de atividades usam as mesmas linhas e a mesma contagem.
import { useMemo } from "react";
import type { EnvStatus, EnvView, UiUpdate } from "../api/types";
import type { EnvInfo, MachineResources, Volume, VolumeRole } from "../protocol/gen";
import {
  DEFAULT_RESOURCE_THRESHOLDS,
  diskTone,
  memoryTone,
  type ResourceThresholds,
  type ResourceTone,
} from "../resources/resources";
import type { CleanupSummary, HubEnv, HubUpdateStatus } from "../protocol/hub-gen";
import { useTower } from "../state/tower";

export interface MaintenanceEnvRow {
  /** Chave estável: o id do ambiente na UI ou `hub:<env_id>`. */
  key: string;
  name: string;
  /** Id do ambiente nesta UI; `undefined` = só o hub o conhece. */
  uiEnv?: string;
  connected: boolean;
  /** `env.info` (o último recebido, mesmo desconectado). */
  info?: EnvInfo;
  /** Ambiente no hub; `undefined` = o hub não o conhece (ou ainda não respondeu). */
  hub?: HubEnv;
  /** Atualização disponível no último `env.info`, só com o ambiente conectado. */
  updateAvailable: boolean;
  /** Limpezas pendentes informadas ao hub (`cleanup.items > 0`). */
  cleanupPending: boolean;
}

export interface MaintenanceInput {
  envs: EnvView[];
  status: Record<string, EnvStatus>;
  infos: Record<string, EnvInfo>;
  hubEnvs: HubEnv[];
  /** `env_id` do daemon → id do ambiente na UI (`hub.envByDaemon`). */
  envByDaemon: Record<string, string>;
}

const hasCleanup = (c: CleanupSummary | null | undefined): boolean => !!c && c.items > 0;

/**
 * Linhas da Visão geral: primeiro os ambientes desta UI, na ordem das
 * Configurações, cada um com o seu registro no hub (pelo `env_id` do último
 * `env.info`); depois os que só o hub conhece. A atualização só conta com o
 * ambiente conectado: desconectado, o `env.info` guardado pode estar velho e
 * não dá para atualizar. A limpeza vem do hub e vale mesmo desconectado.
 */
export function maintenanceRows(i: MaintenanceInput): MaintenanceEnvRow[] {
  const hubByEnv = new Map<string, HubEnv>();
  for (const h of i.hubEnvs) {
    const ui = i.envByDaemon[h.env_id];
    if (ui !== undefined) hubByEnv.set(ui, h);
  }
  const rows: MaintenanceEnvRow[] = i.envs.map((e) => {
    const connected = !!i.status[e.id]?.connected;
    const info = i.infos[e.id];
    const hub = hubByEnv.get(e.id);
    return {
      key: e.id,
      name: e.name,
      uiEnv: e.id,
      connected,
      info,
      hub,
      updateAvailable: connected && !!info?.update?.available?.update_available,
      cleanupPending: hasCleanup(hub?.cleanup),
    };
  });
  const known = new Set(i.envs.map((e) => e.id));
  for (const h of i.hubEnvs) {
    const ui = i.envByDaemon[h.env_id];
    if (ui !== undefined && known.has(ui)) continue;
    rows.push({
      key: `hub:${h.env_id}`,
      name: h.name,
      connected: false,
      hub: h,
      updateAvailable: false,
      cleanupPending: hasCleanup(h.cleanup),
    });
  }
  return rows;
}

/**
 * Pendências de manutenção (o selo da barra de atividades): atualizações
 * disponíveis (ambientes, este app e o hub, #421) mais ambientes com limpeza
 * pendente. O mesmo ambiente com atualização e limpeza conta 2: são duas
 * ações, em seções diferentes.
 */
export function maintenancePendingCount(
  rows: MaintenanceEnvRow[],
  uiUpdate: UiUpdate | null,
  hubUpdate: HubUpdateStatus | null = null,
): number {
  let n = (uiUpdate?.available ? 1 : 0) + (hubUpdate?.available?.update_available ? 1 : 0);
  for (const r of rows) n += (r.updateAvailable ? 1 : 0) + (r.cleanupPending ? 1 : 0);
  return n;
}

/** Linhas e contagem a partir do estado global (`useTower`): nenhuma chamada a mais. */
export function useMaintenanceOverview(): { rows: MaintenanceEnvRow[]; pending: number } {
  const { envs, status, infos, hub, uiUpdate } = useTower();
  const { envs: hubEnvs, envByDaemon, update: hubUpdate } = hub;
  return useMemo(() => {
    const rows = maintenanceRows({ envs, status, infos, hubEnvs, envByDaemon });
    return { rows, pending: maintenancePendingCount(rows, uiUpdate, hubUpdate) };
  }, [envs, status, infos, hubEnvs, envByDaemon, uiUpdate, hubUpdate]);
}

// ---------------------------------------------------------------------------
// Recursos (#382, épico #376): uma linha por ambiente mais a do hub, com o
// disco do volume que importa, a memória, o load e a idade do retrato.

/** Por que a linha não tem números: o "—" e a dica de cada caso. */
export type ResourceMissing =
  /** Versão sem `env.resources`/`hub.resources.get`. */
  | "outdated"
  /** O hub não tem o retrato do ambiente: versão anterior, envio desligado
   * (`report_interval_minutes = 0`) ou primeiro envio ainda a caminho. */
  | "no-report"
  /** O hub não conhece este ambiente (ou ainda não respondeu). */
  | "no-hub-data"
  /** Leitura direta: o ambiente não responde. */
  | "offline"
  /** Primeira leitura ainda a caminho. */
  | "loading";

export interface ResourceRow {
  /** Chave estável: a da linha da Visão geral ou `hub`. */
  key: string;
  name: string;
  kind: "env" | "hub";
  /** Ambiente nesta UI (a linha abre a seção Recursos dele); `undefined` = só o hub o conhece. */
  uiEnv?: string;
  machine?: MachineResources;
  /** Volume do disco da coluna: o dos worktrees (no hub, o do `hub.db`). */
  disk?: Volume;
  /** Quando o retrato foi obtido (ms): `reported_at` do hub ou a hora da leitura direta. */
  at?: number;
  missing?: ResourceMissing;
  diskTone: ResourceTone;
  memoryTone: ResourceTone;
}

/** Leitura direta (`env.resources`, `hub.resources.get`) com a hora em que chegou. */
export interface MachineReading {
  machine?: MachineResources;
  /** Hora local da última leitura boa. */
  at?: number;
  missing?: ResourceMissing;
}

/** Volume com o papel; o da raiz quando nenhum tem. */
export function volumeFor(m: MachineResources, role: VolumeRole): Volume | undefined {
  return m.volumes.find((v) => v.roles.includes(role)) ?? m.volumes.find((v) => v.roles.includes("root"));
}

function resourceRow(
  base: Pick<ResourceRow, "key" | "name" | "kind" | "uiEnv">,
  r: MachineReading,
  role: VolumeRole,
  t: ResourceThresholds,
): ResourceRow {
  const m = r.machine;
  const disk = m ? volumeFor(m, role) : undefined;
  return {
    ...base,
    machine: m,
    disk,
    at: m ? r.at : undefined,
    missing: m ? undefined : (r.missing ?? "loading"),
    diskTone: disk ? diskTone(disk, t) : "ok",
    memoryTone: m ? memoryTone(m.memory, t) : "ok",
  };
}

export interface ResourceRowsInput {
  rows: MaintenanceEnvRow[];
  /** Hub conectado: os ambientes vêm do retrato do hub (`HubEnv.resources`). */
  hubConnected: boolean;
  /** `hub.resources.get`; só com o hub conectado. */
  hub?: MachineReading;
  /** Sem hub: `env.resources` lido direto, por id do ambiente na UI. */
  direct?: Record<string, MachineReading>;
  thresholds?: ResourceThresholds;
}

/**
 * Linhas da tabela Recursos. Com o hub conectado: todos os ambientes da
 * Visão geral pelo último retrato no hub (sem chamar os ambientes) e, no
 * fim, a máquina do hub. Sem hub: só os ambientes conectados direto a esta
 * UI, pelo `env.resources`.
 */
export function resourceRows(i: ResourceRowsInput): ResourceRow[] {
  const t = i.thresholds ?? DEFAULT_RESOURCE_THRESHOLDS;
  if (!i.hubConnected) {
    return i.rows
      .filter((r) => r.uiEnv !== undefined && r.connected)
      .map((r) =>
        resourceRow({ key: r.key, name: r.name, kind: "env", uiEnv: r.uiEnv }, i.direct?.[r.uiEnv!] ?? {}, "worktrees", t),
      );
  }
  const out = i.rows.map((r) => {
    const snap = r.hub?.resources;
    const reading: MachineReading = snap
      ? { machine: snap.machine, at: snap.reported_at }
      : { missing: r.hub ? "no-report" : "no-hub-data" };
    return resourceRow({ key: r.key, name: r.name, kind: "env", uiEnv: r.uiEnv }, reading, "worktrees", t);
  });
  out.push(resourceRow({ key: "hub", name: "Hub", kind: "hub" }, i.hub ?? {}, "data", t));
  return out;
}

/** O pior dos dois tons (o da linha). */
export function worstTone(a: ResourceTone, b: ResourceTone): ResourceTone {
  const rank: Record<ResourceTone, number> = { ok: 0, aviso: 1, critico: 2 };
  return rank[a] >= rank[b] ? a : b;
}
