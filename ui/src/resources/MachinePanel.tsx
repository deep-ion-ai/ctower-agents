import "./resources.css";
import { useId } from "react";
import type { MachineResources } from "../protocol/gen";
import { humanBytes } from "../util/bytes";
import { Bytes, Meter } from "./Meter";
import {
  DEFAULT_RESOURCE_THRESHOLDS,
  ROLE_LABEL,
  diskTone,
  memoryTone,
  num,
  pctOf,
  pctText,
  uptimeText,
  type ResourceThresholds,
} from "./resources";

/**
 * A máquina (`MachineResources`, #377) em quatro cartões: Sistema, CPU,
 * Memória e Discos. Igual para um ambiente (#381) e para o hub (#382).
 */
export function MachinePanel({
  machine: m,
  thresholds = DEFAULT_RESOURCE_THRESHOLDS,
}: {
  machine: MachineResources;
  thresholds?: ResourceThresholds;
}) {
  const id = useId();
  const mem = m.memory;
  return (
    <div className="rs-grid">
      <section className="hub-card" aria-labelledby={`${id}-sys`}>
        <div className="hub-card-head">
          <h3 id={`${id}-sys`}>Sistema</h3>
        </div>
        <dl className="hub-kv">
          <div>
            <dt>SO</dt>
            <dd>{m.os || "—"}</dd>
          </div>
          <div>
            <dt>Kernel</dt>
            <dd className="mono">{m.kernel || "—"}</dd>
          </div>
          <div>
            <dt>Arquitetura</dt>
            <dd className="mono">{m.arch || "—"}</dd>
          </div>
          <div>
            <dt>Máquina</dt>
            <dd className="mono">{m.hostname || "—"}</dd>
          </div>
          <div>
            <dt>Ligada há</dt>
            <dd>{uptimeText(m.uptime_secs)}</dd>
          </div>
        </dl>
        {m.virtualized === "wsl" && (
          <p className="muted hint" role="note">
            Máquina virtual do WSL: a memória e os discos são os da VM, não os do Windows.
          </p>
        )}
      </section>

      <section className="hub-card" aria-labelledby={`${id}-cpu`}>
        <div className="hub-card-head">
          <h3 id={`${id}-cpu`}>CPU</h3>
        </div>
        {m.cpu.usage_pct === null ? (
          <p className="muted">Uso: medindo…</p>
        ) : (
          <Meter label="Uso da CPU" value={m.cpu.usage_pct} max={100} text={pctText(m.cpu.usage_pct)} />
        )}
        <dl className="hub-kv">
          <div>
            <dt>Núcleos</dt>
            <dd>{m.cpu.cores}</dd>
          </div>
          <div>
            <dt>Load average</dt>
            <dd>
              {m.load_avg ? (
                <span title="1, 5 e 15 minutos">
                  {num(m.load_avg.one, 2)} · {num(m.load_avg.five, 2)} · {num(m.load_avg.fifteen, 2)}
                </span>
              ) : (
                <span className="muted">não disponível nesta plataforma</span>
              )}
            </dd>
          </div>
        </dl>
      </section>

      <section className="hub-card" aria-labelledby={`${id}-mem`}>
        <div className="hub-card-head">
          <h3 id={`${id}-mem`}>Memória</h3>
        </div>
        <Meter
          label="Memória usada"
          value={mem.used}
          max={mem.total}
          tone={memoryTone(mem, thresholds)}
          text={`${humanBytes(mem.used)} de ${humanBytes(mem.total)} (${pctText(pctOf(mem.used, mem.total))})`}
          extra={
            <>
              <Bytes value={mem.available} /> disponível
            </>
          }
        />
        {mem.swap.total > 0 ? (
          <Meter
            label="Swap"
            value={mem.swap.used}
            max={mem.swap.total}
            text={`${humanBytes(mem.swap.used)} de ${humanBytes(mem.swap.total)}`}
          />
        ) : (
          <p className="muted">Sem swap.</p>
        )}
      </section>

      <section className="hub-card rs-wide" aria-labelledby={`${id}-disk`}>
        <div className="hub-card-head">
          <h3 id={`${id}-disk`}>Discos</h3>
        </div>
        {m.volumes.length === 0 ? (
          <p className="muted">Nenhum volume informado.</p>
        ) : (
          m.volumes.map((v) => (
            <Meter
              key={v.mount}
              label={v.mount}
              value={v.total - v.free}
              max={v.total}
              tone={diskTone(v, thresholds)}
              text={`${humanBytes(v.free)} livres de ${humanBytes(v.total)} (${pctText(pctOf(v.free, v.total))})`}
              extra={
                <span className="rs-roles" aria-label="Papéis">
                  {v.roles.map((r) => (
                    <span key={r} className="badge">
                      {ROLE_LABEL[r]}
                    </span>
                  ))}
                </span>
              }
            />
          ))
        )}
      </section>
    </div>
  );
}
