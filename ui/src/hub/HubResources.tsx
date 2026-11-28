import { maintenanceTab } from "../maintenance/sections";
import { MachinePanel } from "../resources/MachinePanel";
import { useHubResources } from "../resources/useHubResources";
import { useNav } from "../state/nav";
import { useTower } from "../state/tower";

/**
 * Hub › Recursos (#382, épico #376): a máquina do `cthubd` (SO, CPU,
 * memória e discos) pelo `hub.resources.get`, com o mesmo layout da seção
 * Recursos do ambiente (#381). Relê a cada 5 s enquanto está na tela e a
 * janela visível. Também na web: é só leitura.
 */
export function HubResources() {
  const { web } = useTower();
  const nav = useNav();
  const { data, problem } = useHubResources();

  let body;
  if (problem?.kind === "outdated") {
    body = (
      <section className="hub-card" aria-label="Recursos indisponíveis">
        <p>Este hub não informa os recursos da máquina: atualize o hub para ver os recursos.</p>
        {web ? (
          <p className="muted">A atualização fica no app desktop.</p>
        ) : (
          <div>
            <button type="button" className="btn" onClick={() => nav.openTab(maintenanceTab("hub-updates"))}>
              Ir para Manutenção › Atualizações › Hub ›
            </button>
          </div>
        )}
      </section>
    );
  } else if (!data) {
    body =
      problem?.kind === "error" ? (
        <p role="alert" className="start-error">
          {problem.message}
        </p>
      ) : problem?.kind === "offline" ? (
        <p className="muted">Hub sem conexão agora.</p>
      ) : (
        <p className="muted">Carregando…</p>
      );
  } else {
    body = (
      <>
        {problem && (
          <p role="alert" className="start-error">
            {problem.kind === "error" ? problem.message : "Hub sem conexão agora"}: mostrando a última leitura.
          </p>
        )}
        <MachinePanel machine={data} />
      </>
    );
  }

  return (
    <section aria-labelledby="hub-recursos" className="panel settings-section">
      <h2 id="hub-recursos">Recursos</h2>
      <p className="muted">
        A máquina do <span className="mono">cthubd</span>; o volume com o papel <span className="badge">dados</span> é o do{" "}
        <span className="mono">hub.db</span>.
      </p>
      {body}
    </section>
  );
}
