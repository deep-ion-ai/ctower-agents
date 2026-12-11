import type { EpicExternalBlocker, EpicNode, EpicPlan, HubEnv } from "../protocol/hub-gen";
import {
  areaOverlaps,
  closesLines,
  externalText,
  nodeRef,
  nodeWaits,
  optionText,
  overlapPairs,
  overlaps,
  proposalLine,
  proposalOf,
  proposalTag,
  readyWait,
  runnableEnvs,
  runTone,
  serialOnly,
  splitText,
  unlocks,
  waves,
} from "./epicRun";

function plan(nodes: [number, string[]][], edges: [number, number][]): EpicPlan {
  return {
    run_id: 1,
    version: 1,
    state: "rascunho",
    summary: "",
    nodes: nodes.map(([number, areas], i) => ({
      number,
      position: i,
      model: "sonnet",
      effort: null,
      areas,
      reason: "",
      fingerprint: null,
    })),
    edges: edges.map(([number, blocker]) => ({ number, blocker, reason: "", source: "analysis" })),
    proposals: [],
    session_id: null,
    created_at: 0,
    approved_at: null,
    approved_by: null,
  };
}

test("ondas pelo bloqueante mais tardio; de fora do plano não conta; ciclo no fim", () => {
  const p = plan(
    [
      [11, []],
      [12, []],
      [13, []],
      [14, []],
    ],
    [
      [13, 11],
      [14, 13],
      [14, 12],
      [12, 99],
    ],
  );
  expect(waves(p)).toEqual([[11, 12], [13], [14]]);
  const c = plan(
    [
      [11, []],
      [12, []],
      [13, []],
    ],
    [
      [11, 12],
      [12, 11],
    ],
  );
  expect(waves(c)).toEqual([[13], [11, 12]]);
});

test("#398: dentro da onda, a ordem de início do motor (destrava mais, depois a posição)", () => {
  // O exemplo da issue: 12 depois de 11; 15 e 16 depois de 14.
  const p = plan(
    [11, 12, 13, 14, 15, 16].map((n) => [n, ["crates/schema/"]] as [number, string[]]),
    [
      [12, 11],
      [15, 14],
      [16, 14],
    ],
  );
  expect(waves(p)).toEqual([
    [14, 11, 13],
    [12, 15, 16],
  ]);
  expect(unlocks(p).get(14)).toBe(2);
  expect(unlocks(p).get(11)).toBe(1);
  expect(unlocks(p).get(13)).toBe(0);
});

test("#398: paralelismo efetivo 1 quando todas as sub-issues têm área em comum", () => {
  expect(serialOnly(plan([[11, ["crates/a/"]], [12, ["crates/a/x.rs"]], [13, ["crates/**"]]], []))).toBe(true);
  expect(serialOnly(plan([[11, ["crates/a/"]], [12, ["crates/a/"]], [13, ["docs/"]]], []))).toBe(false);
  expect(serialOnly(plan([[11, ["crates/a/"]], [12, []]], []))).toBe(false);
  expect(serialOnly(plan([[11, ["crates/a/"]]], []))).toBe(false);
});

test("sobreposição de áreas: o critério do motor", () => {
  expect(areaOverlaps("crates/a/", "crates/a/src/lib.rs")).toBe(true);
  expect(areaOverlaps("crates/a", "crates/ab")).toBe(false);
  expect(areaOverlaps("ui/src/*.ts", "ui/src/main.ts")).toBe(true);
  expect(areaOverlaps("crates/a/**", "crates/b/x.rs")).toBe(false);
  const p = plan(
    [
      [11, ["web/checkout/frete.tsx", "api/shipping/**"]],
      [12, ["web/checkout/**"]],
      [13, ["docs/"]],
    ],
    [],
  );
  const o = overlaps(p);
  expect(o.get(11)?.with).toEqual([12]);
  expect([...(o.get(11)?.areas ?? [])]).toEqual(["web/checkout/frete.tsx"]);
  expect(o.get(13)).toBeUndefined();
  expect(overlapPairs(p)).toBe(1);
});

test("Closes de cada sub-issue mesclada e do épico; tons", () => {
  const node = (number: number, state: EpicNode["state"]): EpicNode => ({
    run_id: 1,
    number,
    state,
    prev_state: null,
    session_id: null,
    worktree: null,
    pr: null,
    attempts: 0,
    assumed_since: null,
    reason: null,
    rebase_head: null,
    rebase_at: null,
    updated_at: 0,
  });
  expect(closesLines({ epic: 10 }, [node(12, "mesclada"), node(11, "mesclada"), node(13, "em_pr")])).toEqual([
    "Closes #11",
    "Closes #12",
    "Closes #10",
  ]);
  // #444: a original dividida (#14) saiu do plano e fecha com o épico; a
  // que ficou depois das partes (#15), a parte sem issue e a original com
  // uma parte criada e outra ignorada (#17), não.
  const split = (from: number, keep_original: boolean, issue: number | null) =>
    ({ kind: "dividir", from, keep_original, issue }) as EpicPlan["proposals"][number];
  const p = {
    nodes: [{ number: 15 }],
    proposals: [split(14, false, 40), split(15, true, 41), split(16, false, null), split(17, false, 42), split(17, false, null)],
  };
  expect(closesLines({ epic: 10 }, [node(40, "mesclada")], p as unknown as EpicPlan)).toEqual([
    "Closes #40",
    "Closes #14",
    "Closes #10",
  ]);
  expect(runTone("aguardando_aprovacao")).toBe("attention");
  expect(runTone("aguardando_merge")).toBe("attention");
  expect(runTone("executando")).toBe("running");
});

test("pronta que espera: áreas em comum com uma viva, ou o paralelismo cheio", () => {
  const p = plan(
    [
      [1, ["crates/app/src/a.rs", "docs/roteiro.md"]],
      [2, ["docs/roteiro.md"]],
      [3, ["ui/src/"]],
    ],
    [],
  );
  const n = (number: number, state: EpicNode["state"]) => ({ number, state }) as EpicNode;
  expect(readyWait(p, [n(1, "em_pr"), n(2, "pronta"), n(3, "pronta")], 2, 2)).toBe("aguarda #1 (áreas em comum)");
  expect(readyWait(p, [n(1, "em_pr"), n(2, "pronta"), n(3, "pronta")], 3, 2)).toBeNull();
  expect(readyWait(p, [n(1, "em_pr"), n(2, "pronta"), n(3, "pronta")], 3, 1)).toBe("aguarda vaga no paralelismo");
  // A bloqueada com PR (CI esgotado) segura; sem sessão nem PR, não.
  const bloqueada = (pr: number | null) => ({ number: 1, state: "bloqueada", session_id: null, pr }) as EpicNode;
  expect(readyWait(p, [bloqueada(10), n(2, "pronta")], 2, 2)).toBe("aguarda #1 (áreas em comum)");
  expect(readyWait(p, [bloqueada(null), n(2, "pronta")], 2, 2)).toBeNull();
  // A mesclada não segura ninguém.
  expect(readyWait(p, [n(1, "mesclada"), n(2, "pronta")], 2, 2)).toBeNull();
});

test("ambientes do disparo: atribuído e online, sem filtrar pelo protocolo de sync", () => {
  // O handshake grava o protocolo de sync (1.0), nunca o do RPC do plano.
  const env = (env_id: string, online: boolean, protocol: string | null) =>
    ({ env_id, name: env_id, online, protocol }) as HubEnv;
  const envs = [
    env("ok", true, "1.0"),
    env("offline", false, "1.0"),
    env("mudo", true, null),
    env("sem-projeto", true, "1.0"),
  ];
  const assigned = ["ok", "offline", "mudo"].map((env_id) => ({ env_id }));
  expect(runnableEnvs(envs, assigned).map((e) => e.env_id)).toEqual(["ok", "mudo"]);
  expect(runnableEnvs(envs, [])).toEqual([]);
});

test("propostas no plano (#444): número provisório, selo, divisão e estado", () => {
  const proposals = [
    { kind: "nova", title: "Estorno", from: null, keep_original: false, error: null },
    { kind: "dividir", title: "Parte", from: 12, keep_original: true, error: "403" },
  ];
  const p = { proposals } as unknown as Pick<EpicPlan, "proposals">;
  expect(proposalOf(p, -1)?.title).toBe("Estorno");
  expect(proposalOf(p, 12)).toBeNull();
  expect([nodeRef(p, 12), nodeRef(p, -2), nodeRef(p, -9)]).toEqual(["#12", '"Parte"', "proposta 9"]);
  expect(proposals.map(proposalTag)).toEqual(["nova", "divide #12"]);
  expect(splitText(proposals[0])).toBeNull();
  expect(splitText(proposals[1])).toBe("a #12 fica no plano, depois das partes");
  expect(splitText({ ...proposals[1], keep_original: false })).toMatch(/sai do plano/);
  expect(proposals.map(proposalLine)).toEqual(["Criando a issue no rastreador", "A criação da issue falhou: 403"]);
});

test("texto da resposta conforme o pedido (#444)", () => {
  expect(optionText("issue_fora_do_plano", "ignorar").label).toBe("Ignorar nesta execução");
  expect(optionText("proposta_falhou", "ignorar").hint).toMatch(/saem do plano/);
  expect(optionText("proposta_falhou", "tentar_de_novo").hint).toMatch(/cria de novo/);
  expect(optionText("plano_falhou", "tentar_de_novo").label).toBe("Tentar de novo");
  expect(optionText("plano_falhou", "desconhecida")).toEqual({ label: "desconhecida", hint: "" });
});

test("nodeWaits (#441): internos mesclados saem, externos pendentes à parte", () => {
  const p = plan(
    [
      [11, []],
      [12, []],
      [13, []],
    ],
    [
      [12, 11],
      [13, 12],
      [13, 4],
      [13, 5],
      [13, 6],
    ],
  );
  const st = (number: number, state: EpicNode["state"]) => ({ number, state }) as EpicNode;
  const ext = (number: number, state: EpicExternalBlocker["state"], parent: number | null = 20): EpicExternalBlocker => ({
    number,
    item_ref: `acme/acme-web#${number}`,
    title: state === "unknown" ? null : `Issue ${number}`,
    parent: state === "unknown" ? null : parent,
    state,
    url: null,
    blocks: [13],
  });
  const external = [ext(4, "pending"), ext(5, "ready"), ext(6, "unknown")];
  // A 12 ainda falta: aguarda a 12; a #5 pronta sai.
  let w = nodeWaits(p, [st(11, "mesclada"), st(12, "em_pr"), st(13, "pendente")], external, 13);
  expect(w.internal).toEqual([12]);
  expect(w.external.map((b) => b.number)).toEqual([4, 6]);
  // Mesclada a 12: só os de fora.
  w = nodeWaits(p, [st(11, "mesclada"), st(12, "mesclada"), st(13, "pendente")], external, 13);
  expect(w.internal).toEqual([]);
  expect(w.external.map((b) => b.number)).toEqual([4, 6]);
  // Hub anterior (sem a descrição): o de fora fica no "aguarda", como antes.
  w = nodeWaits(p, [st(11, "mesclada"), st(12, "mesclada"), st(13, "pendente")], [], 13);
  expect(w.internal).toEqual([4, 5, 6]);
  expect(externalText(ext(4, "pending"))).toBe("#4 (épico #20), aberta");
  expect(externalText(ext(6, "unknown"))).toBe("#6, fora do espelho do hub");
});
