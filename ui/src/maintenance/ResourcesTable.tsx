// Manutenção › Visão geral, tabela Recursos (#382, épico #376): cada
// ambiente e o hub numa linha, com o disco, a memória, o load e a idade do
// retrato. Com o hub conectado lê só o que o hub já tem (`hub.envs.list`,
// no estado global, e `hub.resources.get`), sem chamar os ambientes; sem
// hub, o `env.resources` dos ambientes conectados direto.
import { useEffect, useRef, useState, type ReactNode } from "react";
import { RESOURCES_CAPABILITY } from "../env/ResourcesSection";
import { envTab } from "../env/sections";
import { hubTab } from "../hub/sections";
import type { EnvResources } from "../protocol/gen";
import {
  RESOURCES_POLL_MS,
  TONE_TEXT,
  num,
  pctOf,
  pctText,
  resourcesProblem,
  type ResourceTone,
} from "../resources/resources";
import { useHubResources } from "../resources/useHubResources";
import { useVisiblePoll } from "../resources/useVisiblePoll";
import { useNav, type OpenTab } from "../state/nav";
import { useTower } from "../state/tower";
import { humanBytes } from "../util/bytes";
import { ago } from "../util/time";
import {
  resourceRows,
  worstTone,
  type MachineReading,
  type MaintenanceEnvRow,
  type ResourceMissing,
  type ResourceRow,
} from "./overviewRows";

/** Dica do "—" de cada caso. */
const MISSING_TEXT: Record<ResourceMissing, string> = {
  outdated: "atualize para ver os recursos",
  "no-report": "sem retrato no hub: ambiente anterior ou envio desligado",
  "no-hub-data": "o hub não conhece este ambiente",
  offline: "sem resposta agora",
  loading: "lendo…",
};

const HUB_OUTDATED = "atualize o hub para ver os recursos";

export function ResourcesTable({ rows: envRows, now }: { rows: MaintenanceEnvRow[]; now: number }) {
  const { hub } = useTower();
  const hubConnected = hub.connected;
  const hubRead = useHubResources(hubConnected);
  const direct = useDirectResources(envRows, !hubConnected);
  const hubReading: MachineReading = {
    machine: hubRead.data ?? undefined,
    at: hubRead.at ?? undefined,
    missing: hubRead.problem?.kind === "outdated" ? "outdated" : hubRead.problem ? "offline" : "loading",
  };
  const rows = resourceRows({ rows: envRows, hubConnected, hub: hubReading, direct });

  return (
    <section className="panel settings-section" aria-labelledby="maint-ov-res">
      <h2 id="maint-ov-res">Recursos</h2>
      {!hubConnected && (
        <p className="muted hint">
          Sem hub conectado: só os ambientes conectados direto a este app, lidos agora.
        </p>
      )}
      {rows.length === 0 ? (
        <p className="muted">Nenhum ambiente conectado.</p>
      ) : (
        <div className="table-wrap maint-ov">
          <table aria-label="Recursos por máquina">
            <thead>
              <tr>
                <th scope="col">Máquina</th>
                <th scope="col">Disco livre</th>
                <th scope="col">Memória usada</th>
                <th scope="col">Load</th>
                <th scope="col">Retrato</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <ResourceLine key={r.key} r={r} now={now} />
              ))}
            </tbody>
          </table>
        </div>
      )}
      <p className="muted hint">
        Disco: o volume dos worktrees (no hub, o do <span className="mono">hub.db</span>). Load do último minuto.
      </p>
    </section>
  );
}

/** Tom fora do normal, também em texto (não só na cor). */
function Toned({ tone, children }: { tone: ResourceTone; children: ReactNode }) {
  if (tone === "ok") return <>{children}</>;
  return (
    <span className="maint-ov-tone" data-tone={tone}>
      {children} · {TONE_TEXT[tone]}
    </span>
  );
}

function ResourceLine({ r, now }: { r: ResourceRow; now: number }) {
  const nav = useNav();
  const to: OpenTab | undefined =
    r.kind === "hub" ? hubTab("resources") : r.uiEnv !== undefined ? envTab(r.uiEnv, r.name, "resources") : undefined;
  const tone = worstTone(r.diskTone, r.memoryTone);
  const m = r.machine;
  const cell = (label: string, children: ReactNode) => (
    <td data-label={label}>
      {to ? (
        <button type="button" className="maint-ov-link" onClick={() => nav.openTab(to)}>
          {children}
        </button>
      ) : (
        children
      )}
    </td>
  );
  const dash = <span className="muted">—</span>;
  return (
    <tr aria-label={r.name} data-tone={tone === "ok" ? undefined : tone}>
      <th scope="row" className="strong">
        {r.name}
      </th>
      {cell(
        "Disco livre",
        !m ? (
          <>
            {dash}
            <span className="maint-ov-sub">
              {r.kind === "hub" && r.missing === "outdated" ? HUB_OUTDATED : MISSING_TEXT[r.missing ?? "loading"]}
            </span>
          </>
        ) : r.disk ? (
          <>
            <Toned tone={r.diskTone}>
              {humanBytes(r.disk.free)} ({pctText(pctOf(r.disk.free, r.disk.total))})
            </Toned>
            <span className="maint-ov-sub mono">{r.disk.mount}</span>
          </>
        ) : (
          dash
        ),
      )}
      {cell(
        "Memória usada",
        m ? <Toned tone={r.memoryTone}>{pctText(pctOf(m.memory.used, m.memory.total))}</Toned> : dash,
      )}
      {cell(
        "Load",
        m?.load_avg ? (
          <span title="1, 5 e 15 minutos">
            {num(m.load_avg.one, 2)}
            <span className="maint-ov-sub">
              {num(m.load_avg.five, 2)} · {num(m.load_avg.fifteen, 2)}
            </span>
          </span>
        ) : (
          dash
        ),
      )}
      {cell("Retrato", r.at !== undefined ? ago(r.at, now) : dash)}
    </tr>
  );
}

/**
 * Sem hub: `env.resources` de cada ambiente conectado direto, a cada 5 s
 * com a janela visível. Ambiente sem a capability `resources` no
 * `env.info`, ou com o método desconhecido, fica "desatualizado" sem novas
 * chamadas.
 */
function useDirectResources(rows: MaintenanceEnvRow[], enabled: boolean): Record<string, MachineReading> {
  const { api } = useTower();
  const [readings, setReadings] = useState<Record<string, MachineReading>>({});
  const busy = useRef(new Set<string>());
  const rowsRef = useRef(rows);
  rowsRef.current = rows;
  const tick = () => {
      for (const r of rowsRef.current) {
        const env = r.uiEnv;
        if (env === undefined || !r.connected || busy.current.has(env)) continue;
        if (r.info && !r.info.capabilities.includes(RESOURCES_CAPABILITY)) {
          setReadings((s) => (s[env]?.missing === "outdated" ? s : { ...s, [env]: { missing: "outdated" } }));
          continue;
        }
        if (!r.info) continue;
        busy.current.add(env);
        api
          .call<EnvResources>(env, "env.resources")
          .then((d) => setReadings((s) => ({ ...s, [env]: { machine: d.machine, at: Date.now() } })))
          .catch((e) => {
            const p = resourcesProblem(e);
            setReadings((s) => ({
              ...s,
              [env]: { ...s[env], missing: p.kind === "outdated" ? "outdated" : "offline" },
            }));
          })
          .finally(() => busy.current.delete(env));
      }
  };
  useVisiblePoll(tick, RESOURCES_POLL_MS, enabled);
  // Um ambiente que acabou de conectar (ou de mandar o `env.info`) é lido na
  // hora, sem esperar o próximo intervalo.
  const ready = rows
    .filter((r) => r.uiEnv !== undefined && r.connected && r.info)
    .map((r) => r.uiEnv)
    .join(",");
  const tickRef = useRef(tick);
  tickRef.current = tick;
  useEffect(() => {
    if (enabled && ready && document.visibilityState !== "hidden") tickRef.current();
  }, [enabled, ready]);
  return readings;
}
