import { useRef, useState } from "react";
import type { MachineResources } from "../protocol/gen";
import { useTower } from "../state/tower";
import { RESOURCES_POLL_MS, resourcesProblem, type ResourcesProblem } from "./resources";
import { useVisiblePoll } from "./useVisiblePoll";

export interface HubResourcesState {
  /** Última leitura boa (fica na tela se a seguinte falhar). */
  data: MachineResources | null;
  /** Hora local em que a última leitura boa chegou. */
  at: number | null;
  problem: ResourcesProblem | null;
}

/**
 * `hub.resources.get` (#379) a cada 5 s, só com o hub conectado e a janela
 * visível (`useVisiblePoll`). Hub anterior ao método: `problem.kind ===
 * "outdated"`. Usado pela seção Recursos do Hub e pela tabela da
 * Manutenção › Visão geral (#382).
 */
export function useHubResources(enabled = true): HubResourcesState {
  const { api, hub } = useTower();
  const [state, setState] = useState<HubResourcesState>({ data: null, at: null, problem: null });
  const busy = useRef(false);
  useVisiblePoll(
    () => {
      // Uma leitura por vez.
      if (busy.current) return;
      busy.current = true;
      api
        .hubCall<MachineResources>("hub.resources.get")
        .then((data) => setState({ data, at: Date.now(), problem: null }))
        .catch((e) => setState((s) => ({ ...s, problem: resourcesProblem(e) })))
        .finally(() => {
          busy.current = false;
        });
    },
    RESOURCES_POLL_MS,
    enabled && hub.connected,
  );
  return state;
}
