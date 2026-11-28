import { ApiError, RPC_CODES } from "../api/errors";
import type { SessionResources } from "../protocol/gen";
import {
  DEFAULT_RESOURCE_THRESHOLDS,
  diskTone,
  issueText,
  memoryTone,
  pctText,
  resourcesProblem,
  sortByMemory,
  uptimeText,
} from "./resources";

const GB = 1024 ** 3;

test("diskTone: aviso e crítico pelo percentual ou pelo absoluto, o que disparar primeiro", () => {
  // 1 TB: 15% livre = 150 GB; o percentual dispara antes do absoluto.
  expect(diskTone({ total: 1000 * GB, free: 200 * GB })).toBe("ok");
  expect(diskTone({ total: 1000 * GB, free: 140 * GB })).toBe("aviso");
  expect(diskTone({ total: 1000 * GB, free: 40 * GB })).toBe("critico");
  // 50 GB: 30% livre, mas 15 GB < 20 GB; 4 GB < 5 GB.
  expect(diskTone({ total: 50 * GB, free: 15 * GB })).toBe("aviso");
  expect(diskTone({ total: 50 * GB, free: 4 * GB })).toBe("critico");
  expect(diskTone({ total: 0, free: 0 })).toBe("ok");
  // Limiares do hub, quando vierem.
  const t = { ...DEFAULT_RESOURCE_THRESHOLDS, disk_free_pct: 30, disk_free_gb: 1 };
  expect(diskTone({ total: 1000 * GB, free: 200 * GB }, t)).toBe("aviso");
});

test("memoryTone: aviso a partir de 90% usada, crítico a partir de 97%", () => {
  expect(memoryTone({ total: 100, used: 89 })).toBe("ok");
  expect(memoryTone({ total: 100, used: 90 })).toBe("aviso");
  expect(memoryTone({ total: 100, used: 97 })).toBe("critico");
  expect(memoryTone({ total: 0, used: 0 })).toBe("ok");
});

test("textos: uptime, percentual e issue", () => {
  expect(uptimeText(59)).toBe("0 min");
  expect(uptimeText(8 * 60)).toBe("8 min");
  expect(uptimeText(5 * 3600 + 12 * 60)).toBe("5 h 12 min");
  expect(uptimeText(3 * 86_400 + 4 * 3600)).toBe("3 d 4 h");
  expect(uptimeText(2 * 86_400)).toBe("2 d");
  expect(pctText(42.4)).toBe("42%");
  expect(pctText(3.54)).toBe("3,5%");
  expect(pctText(0)).toBe("0%");
  expect(issueText("378")).toBe("#378");
  expect(issueText("ACME-123")).toBe("ACME-123");
});

test("sortByMemory: maior primeiro, sem leitura no fim", () => {
  const row = (id: string, memory: number | null): SessionResources => ({
    session_id: id,
    project_id: 1,
    project: "acme-web",
    work_item_id: 1,
    gh_number: 1,
    issue: "1",
    agent: "claude",
    state: "running",
    pid: memory === null ? null : 10,
    usage: memory === null ? null : { processes: 1, cpu_pct: 0, memory },
  });
  expect(sortByMemory([row("a", 10), row("b", null), row("c", 30)]).map((r) => r.session_id)).toEqual(["c", "a", "b"]);
});

test("resourcesProblem: método desconhecido = desatualizado; sem canal = offline", () => {
  expect(resourcesProblem(new ApiError("método desconhecido: env.resources", RPC_CODES.METHOD_NOT_FOUND))).toEqual({ kind: "outdated" });
  expect(resourcesProblem({ code: RPC_CODES.ENV_OFFLINE, message: "ambiente offline" })).toEqual({ kind: "offline" });
  expect(resourcesProblem(new Error("falhou"))).toEqual({ kind: "error", message: "falhou" });
});
