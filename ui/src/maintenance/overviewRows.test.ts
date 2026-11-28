import { FakeDaemonApi } from "../api/fake";
import type { EnvInfo } from "../protocol/gen";
import { envResources, hubEnv, hubMachine } from "../test/fixtures";
import {
  maintenancePendingCount,
  maintenanceRows,
  resourceRows,
  volumeFor,
  worstTone,
  type MaintenanceInput,
} from "./overviewRows";

const WSL = FakeDaemonApi.wslEnv();
const MAC = { ...FakeDaemonApi.wslEnv("mac"), name: "mac-mini" };

const info = (envId: string, update: boolean) =>
  ({ env_id: envId, update: { available: { update_available: update } } }) as unknown as EnvInfo;
const on = (env: string, connected = true) => ({ env, connected, error: null, since: 0 });
const cleanup = (items: number) => ({ checked_at: 0, items, bytes: items * 1024 });

function input(p: Partial<MaintenanceInput> = {}): MaintenanceInput {
  return {
    envs: [WSL, MAC],
    status: { wsl: on("wsl"), mac: on("mac") },
    infos: { wsl: info("d-wsl", true), mac: info("d-mac", false) },
    hubEnvs: [hubEnv({ env_id: "d-wsl", cleanup: cleanup(0) }), hubEnv({ env_id: "d-mac", cleanup: cleanup(2) })],
    envByDaemon: { "d-wsl": "wsl", "d-mac": "mac" },
    ...p,
  };
}

test("junta cada ambiente da UI ao seu registro no hub; um com atualização e outro com limpeza = 2", () => {
  const rows = maintenanceRows(input());
  expect(rows.map((r) => [r.key, r.updateAvailable, r.cleanupPending, r.hub?.env_id])).toEqual([
    ["wsl", true, false, "d-wsl"],
    ["mac", false, true, "d-mac"],
  ]);
  expect(maintenancePendingCount(rows, null)).toBe(2);
});

test("o mesmo ambiente com atualização e limpeza conta 2; o app com versão nova, mais 1", () => {
  const rows = maintenanceRows(input({ hubEnvs: [hubEnv({ env_id: "d-wsl", cleanup: cleanup(1) })] }));
  expect(maintenancePendingCount(rows, null)).toBe(2);
  const app = { current: "0.1.0", available: { version: "0.2.0", notes: null, date: null }, error: null };
  expect(maintenancePendingCount(rows, app)).toBe(3);
});

test("desconectado: a atualização não conta, a limpeza do hub sim", () => {
  const rows = maintenanceRows(
    input({ status: { wsl: on("wsl", false), mac: on("mac", false) } }),
  );
  expect(rows.map((r) => [r.connected, r.updateAvailable, r.cleanupPending])).toEqual([
    [false, false, false],
    [false, false, true],
  ]);
  expect(maintenancePendingCount(rows, null)).toBe(1);
});

test("ambientes que só o hub conhece vão no fim, sem ambiente da UI", () => {
  const rows = maintenanceRows(
    input({ hubEnvs: [hubEnv({ env_id: "d-note", name: "notebook", cleanup: cleanup(3) })] }),
  );
  expect(rows.map((r) => [r.key, r.name, r.uiEnv, r.cleanupPending])).toEqual([
    ["wsl", "ctower-agents (WSL)", "wsl", false],
    ["mac", "mac-mini", "mac", false],
    ["hub:d-note", "notebook", undefined, true],
  ]);
  expect(maintenancePendingCount(rows, null)).toBe(2);
});

// Recursos (#382).
const GB = 1024 ** 3;
const snapshot = (reported_at: number) => ({ machine: envResources().machine, ct_usage: null, collected_at: 1, reported_at });

test("recursos com o hub: cada ambiente pelo retrato do hub, sem o retrato '—' com o motivo, e o hub no fim", () => {
  const rows = resourceRows({
    rows: maintenanceRows(
      input({
        hubEnvs: [
          hubEnv({ env_id: "d-wsl", resources: snapshot(1000) }),
          // O hub conhece o mac, mas ele nunca mandou o retrato (versão anterior).
          hubEnv({ env_id: "d-mac" }),
          hubEnv({ env_id: "d-note", name: "notebook", resources: snapshot(2000) }),
        ],
      }),
    ),
    hubConnected: true,
    hub: { machine: hubMachine(), at: 3000 },
  });
  expect(rows.map((r) => [r.key, r.kind, r.uiEnv, r.disk?.mount, r.at, r.missing, r.diskTone, r.memoryTone])).toEqual([
    // /home com 3 GB livres de 100: crítico.
    ["wsl", "env", "wsl", "/home", 1000, undefined, "critico", "ok"],
    ["mac", "env", "mac", undefined, undefined, "no-report", "ok", "ok"],
    ["hub:d-note", "env", undefined, "/home", 2000, undefined, "critico", "ok"],
    // Hub: o volume do hub.db (papel data) e a memória em 92% (aviso).
    ["hub", "hub", undefined, "/srv", 3000, undefined, "ok", "aviso"],
  ]);
});

test("recursos com o hub: ambiente que o hub não conhece e hub ainda sem leitura", () => {
  const rows = resourceRows({ rows: maintenanceRows(input({ hubEnvs: [] })), hubConnected: true });
  expect(rows.map((r) => [r.key, r.missing])).toEqual([
    ["wsl", "no-hub-data"],
    ["mac", "no-hub-data"],
    ["hub", "loading"],
  ]);
});

test("recursos sem hub: só os ambientes conectados direto, pelo env.resources, sem a linha do hub", () => {
  const rows = resourceRows({
    rows: maintenanceRows(input({ status: { wsl: on("wsl"), mac: on("mac", false) }, hubEnvs: [] })),
    hubConnected: false,
    hub: { machine: hubMachine(), at: 1 },
    direct: { wsl: { machine: envResources().machine, at: 500 }, mac: { machine: envResources().machine, at: 500 } },
  });
  expect(rows.map((r) => [r.key, r.at, r.disk?.mount])).toEqual([["wsl", 500, "/home"]]);
  // Sem leitura ainda: "—" lendo.
  const empty = resourceRows({ rows: maintenanceRows(input({ hubEnvs: [] })), hubConnected: false });
  expect(empty.map((r) => [r.key, r.missing])).toEqual([
    ["wsl", "loading"],
    ["mac", "loading"],
  ]);
});

test("volume da coluna: o do papel, senão a raiz; o pior tom da linha", () => {
  const m = hubMachine({ volumes: [{ mount: "/", total: 10 * GB, free: 9 * GB, roles: ["root"] }] });
  expect(volumeFor(m, "worktrees")?.mount).toBe("/");
  expect(volumeFor(hubMachine({ volumes: [] }), "data")).toBeUndefined();
  expect(worstTone("ok", "aviso")).toBe("aviso");
  expect(worstTone("critico", "aviso")).toBe("critico");
  expect(worstTone("ok", "ok")).toBe("ok");
});
