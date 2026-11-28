import { useRef, useState } from "react";
import type { EnvView } from "../api/types";
import { maintenanceTab } from "../maintenance/sections";
import type { EnvResources, SessionResources } from "../protocol/gen";
import { MachinePanel } from "../resources/MachinePanel";
import { Bytes } from "../resources/Meter";
import {
  RESOURCES_POLL_MS,
  issueText,
  num,
  resourcesProblem,
  sortByMemory,
  type ResourcesProblem,
} from "../resources/resources";
import { useVisiblePoll } from "../resources/useVisiblePoll";
import { useNav } from "../state/nav";
import { useTower } from "../state/tower";
import { humanBytes } from "../util/bytes";
import { ago } from "../util/time";
import { envTab } from "./sections";

/** Capability do `env.info` com o `env.resources` (#378). */
export const RESOURCES_CAPABILITY = "resources";

/**
 * Recursos (#381, épico #376): a máquina, o disco ocupado pelo Control
 * Tower e a CPU e memória das sessões vivas, pelo `env.resources` (na web,
 * pelo `hub.env.call`). Relê a cada 5 s enquanto a seção está na tela e a
 * janela visível. No desktop, um `env.info` sem a capability já diz que o
 * ambiente é antigo, sem chamar (e a leitura espera o `env.info`); na web
 * (sem `env.info`), o método desconhecido diz o mesmo.
 */
export function ResourcesSection({ env }: { env: EnvView }) {
  const { api, infos, status, web } = useTower();
  const info = infos[env.id];
  const connected = web || !!status[env.id]?.connected;
  const lacksCapability = !!info && !info.capabilities.includes(RESOURCES_CAPABILITY);
  const [data, setData] = useState<EnvResources | null>(null);
  const [problem, setProblem] = useState<ResourcesProblem | null>(null);
  const busy = useRef(false);

  useVisiblePoll(
    () => {
      // Uma leitura por vez: um ambiente lento não empilha chamadas.
      if (busy.current) return;
      busy.current = true;
      api
        .call<EnvResources>(env.id, "env.resources")
        .then((r) => {
          setData(r);
          setProblem(null);
        })
        .catch((e) => setProblem(resourcesProblem(e)))
        .finally(() => {
          busy.current = false;
        });
    },
    RESOURCES_POLL_MS,
    connected && (web || !!info) && !lacksCapability,
  );

  if (lacksCapability || problem?.kind === "outdated") return <Outdated env={env} />;
  if (!connected) return <p className="muted">Sem conexão: o daemon não responde agora.</p>;
  if (!data) {
    if (problem?.kind === "offline") return <p className="muted">Ambiente sem conexão com o hub agora.</p>;
    if (problem?.kind === "error") return <p role="alert" className="start-error">{problem.message}</p>;
    return <p className="muted">Carregando…</p>;
  }
  return (
    <>
      {problem && (
        <p role="alert" className="start-error">
          {problem.kind === "error" ? problem.message : "Ambiente sem conexão agora"}: mostrando a última leitura.
        </p>
      )}
      <MachinePanel machine={data.machine} />
      <CtUsageCard env={env} data={data} />
      <SessionsCard env={env.id} rows={data.sessions} />
    </>
  );
}

/** Ambiente sem o `env.resources`: o atalho para Atualização (só no desktop). */
function Outdated({ env }: { env: EnvView }) {
  const { web } = useTower();
  const nav = useNav();
  return (
    <section className="hub-card" aria-label="Recursos indisponíveis">
      <p>Este ambiente não informa os recursos da máquina: atualize o ambiente para ver os recursos.</p>
      {web ? (
        <p className="muted">A atualização fica no app desktop.</p>
      ) : (
        <div>
          <button type="button" className="btn" onClick={() => nav.openTab(envTab(env.id, env.name, "update"))}>
            Ir para Atualização ›
          </button>
        </div>
      )}
    </section>
  );
}

/** Disco ocupado pelo Control Tower, da última medição em segundo plano. */
function CtUsageCard({ env, data }: { env: EnvView; data: EnvResources }) {
  const { web } = useTower();
  const nav = useNav();
  const u = data.ct_usage;
  const id = `env-ct-usage-${env.id}`;
  return (
    <section className="hub-card" aria-labelledby={id}>
      <div className="hub-card-head">
        <h3 id={id}>Uso pelo Control Tower</h3>
      </div>
      {!u ? (
        <p className="muted">
          Ainda não medido: a medição roda em segundo plano logo depois do boot do daemon e a cada{" "}
          <span className="mono">[resources].usage_interval_minutes</span> (0 desliga).
        </p>
      ) : (
        <>
          <dl className="hub-kv">
            <div>
              <dt>Worktrees</dt>
              <dd>
                <Bytes value={u.worktrees} /> <span className="muted small">sem os target/</span>
              </dd>
            </div>
            <div>
              <dt>
                <span className="mono">target/</span>
              </dt>
              <dd>
                <Bytes value={u.target} />
              </dd>
            </div>
            <div>
              <dt>Transcripts</dt>
              <dd>
                <Bytes value={u.transcripts} />
              </dd>
            </div>
            <div>
              <dt>Total</dt>
              <dd className="strong">{humanBytes(u.worktrees + u.target + u.transcripts)}</dd>
            </div>
          </dl>
          {/* A idade pelo relógio do ambiente: não depende do relógio deste app. */}
          <p className="muted hint">Medido {ago(u.measured_at, data.collected_at)}.</p>
        </>
      )}
      {web ? (
        <p className="muted">A limpeza fica no app desktop.</p>
      ) : (
        <div>
          <button type="button" className="btn" onClick={() => nav.openTab(maintenanceTab("cleanup", env.id))}>
            Abrir a limpeza de {env.name} ›
          </button>
        </div>
      )}
    </section>
  );
}

/** CPU e memória de cada sessão viva, pela memória; cada linha abre a sessão. */
function SessionsCard({ env, rows }: { env: string; rows: SessionResources[] }) {
  const nav = useNav();
  const id = `env-sessions-${env}`;
  return (
    <section className="hub-card" aria-labelledby={id}>
      <div className="hub-card-head">
        <h3 id={id}>Sessões · {rows.length}</h3>
      </div>
      {rows.length === 0 ? (
        <p className="muted">Nenhuma sessão viva.</p>
      ) : (
        <table className="rs-table" aria-labelledby={id}>
          <thead>
            <tr>
              <th scope="col">Sessão</th>
              <th scope="col" className="rs-num">
                Processos
              </th>
              <th scope="col" className="rs-num">
                CPU
              </th>
              <th scope="col" className="rs-num" aria-sort="descending">
                Memória
              </th>
            </tr>
          </thead>
          <tbody>
            {sortByMemory(rows).map((r) => {
              const empty = r.pid === null ? "sem PTY" : "—";
              return (
                <tr key={r.session_id}>
                  <td>
                    <button
                      type="button"
                      className="link-btn"
                      title="Abrir a sessão"
                      onClick={() => nav.openTerminal({ env, session: r.session_id })}
                    >
                      {r.project} {issueText(r.issue)}
                    </button>{" "}
                    <span className="muted small">
                      {r.agent}
                      {r.pid !== null ? ` · pid ${r.pid}` : ""}
                    </span>
                  </td>
                  <td className="rs-num" data-label="Processos">
                    {r.usage ? r.usage.processes : <span className="muted">{empty}</span>}
                  </td>
                  <td className="rs-num" data-label="CPU">
                    {r.usage?.cpu_pct != null ? (
                      `${num(r.usage.cpu_pct, 1)}%`
                    ) : (
                      <span className="muted">{r.usage ? "medindo…" : empty}</span>
                    )}
                  </td>
                  <td className="rs-num" data-label="Memória">
                    {r.usage ? <Bytes value={r.usage.memory} /> : <span className="muted">{empty}</span>}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      <p className="muted hint">CPU em % de um núcleo (passa de 100% com mais de um ocupado); memória residente somada da árvore de processos.</p>
    </section>
  );
}
