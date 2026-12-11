// Hub › Execução de épicos (#304): a aprovação do plano (ondas, sobreposição
// de áreas, modelo editável, aprovar com paralelismo e /code-review) e a
// execução (fila de decisões, devolver ao motor, pausar), contra a RPC
// `hub.epic_run.*` falsa.
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "../App";
import { FakeDaemonApi } from "../api/fake";
import type { EpicNode, EpicPlan, EpicProposal, EpicRun, EpicRunView, HubEnv } from "../protocol/hub-gen";
import { dashboard, envInfo, hubEnv, hubInfo, hubProject, hubProjectView, hubStatus, HUB_DASHBOARD } from "../test/fixtures";

const NOW = Date.now();

function run(r: Partial<EpicRun> = {}): EpicRun {
  return {
    id: 7,
    project_id: 1,
    owner: "acme",
    repo: "acme-web",
    epic: 120,
    env_id: "env-a",
    status: "aguardando_aprovacao",
    plan_version: null,
    max_parallel: 2,
    code_review: false,
    started_by: "desktop",
    plan_session: null,
    plan_model: null,
    plan_effort: null,
    integration_session: null,
    integration_pr_floor: null,
    paused_reason: null,
    resume_at: null,
    created_at: NOW,
    updated_at: NOW,
    ended_at: null,
    ...r,
  };
}

function proposal(p: Partial<EpicProposal> = {}): EpicProposal {
  return {
    kind: "nova",
    title: "Proposta",
    body: "",
    from: null,
    keep_original: false,
    model: "sonnet",
    effort: null,
    areas: [],
    blocked_by: [],
    blocks: [],
    position: 3,
    reason: "faltou",
    issue: null,
    error: null,
    ignored: false,
    ...p,
  };
}

const PLAN: EpicPlan = {
  run_id: 7,
  version: 1,
  state: "rascunho",
  summary: "A #121 define o modelo que a #124 usa.",
  nodes: [
    { number: 121, position: 0, model: "sonnet", effort: "medium", areas: ["api/cart/**"], reason: "", fingerprint: null },
    {
      number: 122,
      position: 1,
      model: "sonnet",
      effort: null,
      areas: ["web/checkout/frete.tsx"],
      reason: "",
      fingerprint: null,
    },
    { number: 124, position: 2, model: "opus", effort: "high", areas: ["web/checkout/**"], reason: "", fingerprint: null },
  ],
  edges: [{ number: 124, blocker: 121, reason: "usa o modelo", source: "analysis" }],
  proposals: [proposal({ title: "Estorno" })],
  session_id: "s-plano",
  created_at: NOW,
  approved_at: null,
  approved_by: null,
};

function node(number: number, state: EpicNode["state"], n: Partial<EpicNode> = {}): EpicNode {
  return {
    run_id: 7,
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
    updated_at: NOW,
    ...n,
  };
}

function view(v: Partial<EpicRunView> = {}): EpicRunView {
  return {
    run: run(),
    plan: PLAN,
    approved: null,
    preview: null,
    nodes: [],
    decisions: [],
    events: [],
    titles: { 120: "Checkout em etapas", 121: "Modelo do carrinho", 122: "Cálculo de frete", 124: "Pagamento" },
    last_tick_at: NOW,
    epic_pr: null,
    log: [],
    cycle_error: null,
    external: [],
    external_stop: [],
    ...v,
  };
}

function desktop(v: EpicRunView, envs: HubEnv[] = [hubEnv()]) {
  const api = new FakeDaemonApi()
    .on("dashboard.get", dashboard({ projects: [] }))
    .on("env.info", envInfo())
    .withHub("ws://mac-mini:7879/ws")
    .onHub("hub.info", hubInfo({ protocol: "1.26" }))
    .onHub("hub.status", hubStatus())
    .onHub("hub.projects.list", [hubProjectView(hubProject())])
    .onHub("hub.envs.list", envs)
    .onHub("hub.dashboard.get", HUB_DASHBOARD)
    .onHub("hub.epic_run.list", [v.run])
    .onHub("hub.epic_run.status", v)
    .onHub("hub.epic_run.set_node", PLAN)
    .onHub("hub.epic_run.approve", run({ status: "executando", plan_version: 1 }))
    .onHub("hub.epic_run.decide", {})
    .onHub("hub.epic_run.handback", node(124, "em_pr"))
    .onHub("hub.epic_run.pause", run({ status: "pausado" }))
    .onHub("hub.epic_run.replan", run({ status: "replanejando" }))
    .onHub("hub.epic_run.cancel", run({ status: "cancelado" }))
    .onHub("hub.epic_run.set_code_review", run({ status: "executando", code_review: true }));
  const { unmount } = render(<App api={api} initial={{ name: "hub", section: "epic-runs", run: v.run.id }} />);
  return { api, user: userEvent.setup(), unmount };
}

test("aprovação: ondas, sobreposição, modelo editável e aprovar com paralelismo e code-review", async () => {
  const { api, user } = desktop(view());
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  expect(await within(panel).findByLabelText("Estado da execução")).toHaveTextContent("Plano aguardando sua aprovação");
  const waves = within(panel).getByRole("list", { name: "Ondas do plano" });
  const w1 = within(waves).getByRole("listitem", { name: "Onda 1" });
  expect(within(w1).getByRole("article", { name: "#121" })).toBeInTheDocument();
  expect(within(w1).getByText(/2 em paralelo/)).toBeInTheDocument();
  const w2 = within(waves).getByRole("listitem", { name: "Onda 2" });
  expect(within(w2).getByRole("article", { name: "#124" })).toHaveTextContent("Depois de #121");
  expect(within(panel).getByRole("article", { name: "#122" })).toHaveTextContent(
    "Área sobreposta com #124: não rodam juntas",
  );
  expect(within(panel).getByText("A #121 define o modelo que a #124 usa.")).toBeInTheDocument();
  expect(within(panel).getByRole("region", { name: "Propostas da sessão de plano" })).toHaveTextContent("Estorno");

  await user.selectOptions(within(panel).getByLabelText("Modelo de #122"), "haiku");
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.set_node")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.set_node")[0].params).toEqual({
    run_id: 7,
    number: 122,
    model: "haiku",
    effort: null,
  });

  const par = within(panel).getByLabelText("Sessões em paralelo");
  await user.clear(par);
  await user.type(par, "3");
  await user.click(within(panel).getByLabelText(/Rodar \/code-review na integração/));
  await user.click(within(panel).getByRole("button", { name: "Aprovar e executar" }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.approve")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.approve")[0].params).toEqual({
    run_id: 7,
    version: 1,
    max_parallel: 3,
    code_review: true,
  });
});

test("aprovação (#398): ordem de início na onda e aviso de paralelismo efetivo", async () => {
  const serial: EpicPlan = {
    ...PLAN,
    nodes: PLAN.nodes.map((n) => ({ ...n, areas: ["web/checkout/**"] })),
    edges: [{ number: 124, blocker: 122, reason: "", source: "analysis" }],
  };
  const { user } = desktop(view({ plan: serial }));
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const w1 = within(await within(panel).findByRole("list", { name: "Ondas do plano" })).getByRole("listitem", {
    name: "Onda 1",
  });
  // A #122 destrava a #124: começa antes da #121, mesmo depois no plano.
  const cards = within(w1).getAllByRole("article");
  expect(cards.map((c) => c.getAttribute("aria-label"))).toEqual(["#122", "#121"]);
  expect(cards[0]).toHaveTextContent("1º");
  expect(cards[0]).toHaveTextContent("Destrava 1 sub-issue");
  expect(within(panel).getByRole("note", { name: "Paralelismo efetivo" })).toHaveTextContent(
    "As áreas em comum fazem as sub-issues rodarem uma por vez",
  );
  const par = within(panel).getByLabelText("Sessões em paralelo");
  await user.clear(par);
  await user.type(par, "1");
  expect(within(panel).queryByRole("note", { name: "Paralelismo efetivo" })).not.toBeInTheDocument();
});

test("aprovação: sem área comum a todas, sem aviso de paralelismo", async () => {
  desktop(view());
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  await within(panel).findByRole("list", { name: "Ondas do plano" });
  expect(within(panel).queryByRole("note", { name: "Paralelismo efetivo" })).not.toBeInTheDocument();
});

test("aprovação: nó sem modelo trava o Aprovar", async () => {
  const p = { ...PLAN, nodes: PLAN.nodes.map((n) => (n.number === 124 ? { ...n, model: null, effort: null } : n)) };
  desktop(view({ plan: p }));
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  expect(await within(panel).findByRole("button", { name: "Aprovar e executar" })).toBeDisabled();
});

test("aprovação (#444): as propostas entram nas ondas como nós provisórios, com modelo editável", async () => {
  // A divisão da #124 em duas partes; a primeira espera a #121, a segunda a
  // primeira. A #124 sai do plano.
  const parts = [
    proposal({ kind: "dividir", from: 124, title: "Pagamento: API", position: 2 }),
    proposal({ kind: "dividir", from: 124, title: "Pagamento: tela", position: 2, model: null }),
  ];
  const plan: EpicPlan = { ...PLAN, proposals: parts };
  const preview: EpicPlan = {
    ...plan,
    nodes: [
      PLAN.nodes[0],
      PLAN.nodes[1],
      { number: -1, position: 2, model: "sonnet", effort: null, areas: [], reason: "", fingerprint: null },
      { number: -2, position: 3, model: null, effort: null, areas: [], reason: "", fingerprint: null },
    ],
    edges: [
      { number: -1, blocker: 121, reason: "", source: "analysis" },
      { number: -2, blocker: -1, reason: "", source: "analysis" },
    ],
  };
  const { api, user } = desktop(view({ plan, preview }));
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const waves = await within(panel).findByRole("list", { name: "Ondas do plano" });
  expect(within(waves).queryByRole("article", { name: "#124" })).not.toBeInTheDocument();
  const w2 = within(waves).getByRole("listitem", { name: "Onda 2" });
  const api1 = within(w2).getByRole("article", { name: "Proposta Pagamento: API" });
  expect(api1).toHaveTextContent("divide #124");
  expect(api1).toHaveTextContent("Depois de #121");
  const w3 = within(waves).getByRole("listitem", { name: "Onda 3" });
  expect(within(w3).getByRole("article", { name: "Proposta Pagamento: tela" })).toHaveTextContent(
    'Depois de "Pagamento: API"',
  );
  const props = within(panel).getByRole("region", { name: "Propostas da sessão de plano" });
  expect(props).toHaveTextContent("a #124 sai do plano; quem dependia dela espera as partes");
  // A parte sem modelo trava o Aprovar até escolher um.
  expect(within(panel).getByRole("button", { name: "Aprovar e executar" })).toBeDisabled();
  await user.selectOptions(within(panel).getByLabelText('Modelo de "Pagamento: tela"'), "haiku");
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.set_node")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.set_node")[0].params).toEqual({
    run_id: 7,
    number: -2,
    model: "haiku",
    effort: null,
  });
});

test("execução (#444): proposta sem issue aparece no plano, e os pedidos novos têm o texto da origem", async () => {
  const plan: EpicPlan = {
    ...PLAN,
    state: "aprovado",
    nodes: [...PLAN.nodes, { number: -1, position: 3, model: "sonnet", effort: null, areas: [], reason: "", fingerprint: null }],
    edges: [...PLAN.edges, { number: -1, blocker: 124, reason: "", source: "analysis" }],
    proposals: [proposal({ title: "Estorno", error: "403 sem permissão" })],
  };
  const decision = (id: number, number: number | null, origin: "proposta_falhou" | "issue_fora_do_plano", options: string[]) => ({
    id,
    run_id: 7,
    number,
    origin,
    text: `pedido ${id}`,
    options,
    answer: null,
    created_at: NOW,
    answered_at: null,
    answered_by: null,
  });
  const v = view({
    run: run({ status: "executando", plan_version: 1 }),
    plan,
    nodes: [node(121, "mesclada"), node(122, "pendente"), node(124, "pendente")],
    decisions: [
      decision(1, null, "proposta_falhou", ["tentar_de_novo", "ignorar", "replanejar"]),
      decision(2, 130, "issue_fora_do_plano", ["incluir", "ignorar", "fechar"]),
    ],
  });
  const { api, user } = desktop(v);
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const card = await within(panel).findByRole("article", { name: "Proposta Estorno" });
  expect(card).toHaveTextContent("nova");
  expect(card).toHaveTextContent("A criação da issue falhou: 403 sem permissão");
  const queue = within(panel).getByRole("region", { name: "Decisões pendentes" });
  expect(queue).toHaveTextContent("uma proposta do plano ficou sem a issue");
  expect(queue).toHaveTextContent("sub-issue aberta do épico fora do plano");
  expect(within(queue).getByRole("button", { name: /Ignorar nesta execução/ })).toBeInTheDocument();
  expect(within(queue).getByRole("button", { name: /Incluir \(replanejar\)/ })).toBeInTheDocument();
  await user.click(within(queue).getByRole("button", { name: /Fechar a issue/ }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.decide")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.decide")[0].params).toEqual({ decision_id: 2, answer: "fechar" });
});

test("execução: decisões com as opções, aguardar com bloqueante, devolver ao motor e pausar", async () => {
  const approved = { ...PLAN, state: "aprovado" as const };
  const v = view({
    run: run({ status: "executando", plan_version: 1, max_parallel: 3 }),
    plan: approved,
    nodes: [
      node(121, "mesclada", { pr: 131 }),
      node(122, "bloqueada", { session_id: "s-122" }),
      node(124, "assumida", { session_id: "s-124", assumed_since: NOW - 4 * 60_000 }),
    ],
    decisions: [
      {
        id: 9,
        run_id: 7,
        number: 122,
        origin: "plano_errado",
        text: "#122: falta a tabela de endereços. Sugestão: esperar a #127",
        options: ["aguardar", "replanejar"],
        answer: null,
        created_at: NOW,
        answered_at: null,
        answered_by: null,
      },
    ],
    events: [{ id: 1, run_id: 7, at: NOW, kind: "decision_requested", number: 122, reason: null, message: "#122 pediu decisão" }],
  });
  const { api, user } = desktop(v);
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const queue = await within(panel).findByRole("region", { name: "Decisões pendentes" });
  expect(queue).toHaveTextContent("a sessão informou que o plano está errado");
  expect(queue).toHaveTextContent("Sugestão: esperar a #127");
  expect(within(queue).getByRole("button", { name: /Replanejar/ })).toBeInTheDocument();
  await user.type(within(queue).getByLabelText("Issue que a sub-issue espera"), "127");
  await user.click(within(queue).getByRole("button", { name: /Aguardar/ }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.decide")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.decide")[0].params).toEqual({ decision_id: 9, answer: "aguardar", blocker: 127 });

  expect(within(panel).getByRole("article", { name: "#121" })).toHaveTextContent("Mesclada na wip · PR #131");
  const prLink = within(within(panel).getByRole("article", { name: "#121" })).getByRole("link", { name: "PR #131" });
  expect(prLink).toHaveAttribute("href", expect.stringMatching(/\/pull\/131$/));
  await user.click(prLink);
  expect(api.opened).toEqual([expect.stringMatching(/\/pull\/131$/)]);
  const assumed = within(panel).getByRole("article", { name: "#124" });
  expect(assumed).toHaveTextContent("Assumida por você");
  expect(within(assumed).getByRole("button", { name: "Devolver ao motor" })).toHaveAccessibleDescription(
    /o motor volta a conduzir esta sub-issue/,
  );
  await user.click(within(assumed).getByRole("button", { name: "Devolver ao motor" }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.handback")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.handback")[0].params).toEqual({ run_id: 7, number: 124 });
  expect(within(panel).getByRole("region", { name: "Eventos do motor" })).toHaveTextContent("#122 pediu decisão");

  // /code-review da integração: liga depois da aprovação (#341).
  const vagas = within(panel).getByRole("region", { name: "Vagas" });
  await user.click(within(vagas).getByRole("button", { name: "Ligar" }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.set_code_review")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.set_code_review")[0].params).toEqual({ run_id: 7, code_review: true });

  await user.click(within(panel).getByRole("button", { name: "Pausar" }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.pause")).toHaveLength(1));
});

test("espera externa (#441): destaque no card, aviso do desconhecido e banner com as saídas", async () => {
  const approved: EpicPlan = {
    ...PLAN,
    state: "aprovado",
    edges: [
      { number: 124, blocker: 121, reason: "usa o modelo", source: "analysis" },
      { number: 124, blocker: 4, reason: "contrato", source: "manual" },
      { number: 122, blocker: 8, reason: "outro", source: "manual" },
    ],
  };
  const v = view({
    run: run({ status: "executando", plan_version: 1 }),
    plan: approved,
    nodes: [node(121, "mesclada", { pr: 131 }), node(122, "pendente"), node(124, "pendente")],
    external: [
      {
        number: 4,
        item_ref: "acme/acme-web#4",
        title: "Contrato da API",
        parent: 20,
        state: "pending",
        url: "https://github.example/acme/acme-web/issues/4",
        blocks: [124],
      },
      { number: 8, item_ref: "acme/acme-web#8", title: null, parent: null, state: "unknown", url: null, blocks: [122] },
    ],
    external_stop: [4, 8],
  });
  const { api, user } = desktop(v);
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const card = await within(panel).findByRole("article", { name: "#124" });
  // A #121 já mesclada não aparece como "aguarda".
  expect(card).not.toHaveTextContent("aguarda #121");
  const ext = within(card).getByRole("note", { name: "Fora do épico: #4" });
  expect(ext).toHaveTextContent("fora do épico");
  expect(ext).toHaveTextContent("Contrato da API · épico #20 · aberta");
  expect(within(ext).getByRole("link", { name: "#4" })).toHaveAttribute(
    "href",
    "https://github.example/acme/acme-web/issues/4",
  );
  expect(ext).toHaveAttribute("data-tone", "attention");
  const unknown = within(within(panel).getByRole("article", { name: "#122" })).getByRole("note", {
    name: "Fora do épico: #8",
  });
  expect(unknown).toHaveAttribute("data-tone", "warn");
  expect(unknown).toHaveTextContent("fora do espelho do hub");

  const banner = within(panel).getByRole("status", { name: "Aguardando issue fora do épico" });
  expect(banner).toHaveTextContent("#4 (épico #20), aberta; #8, fora do espelho do hub");
  expect(within(banner).getByRole("link", { name: "Abrir #4" })).toBeInTheDocument();
  await user.click(within(banner).getByRole("button", { name: "Replanejar sem a dependência" }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.replan")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.replan")[0].params).toEqual({
    run_id: 7,
    reason: "remover a dependência de #4, #8, fora do épico",
  });
  await user.click(within(banner).getByRole("button", { name: "Pausar" }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.pause")).toHaveLength(1));
});

test("espera externa (#441): sem parada, sem banner", async () => {
  desktop(view({ run: run({ status: "executando", plan_version: 1 }), plan: { ...PLAN, state: "aprovado" } }));
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  await within(panel).findByRole("list", { name: "Sub-issues" });
  expect(within(panel).queryByRole("status", { name: "Aguardando issue fora do épico" })).toBeNull();
});

test("motor travado (#395): faixa no topo e Log do motor com repetições e o já resolvido", async () => {
  const stuck = {
    id: 2,
    run_id: 7,
    level: "erro" as const,
    message: "transição inválida do nó #121: pendente -> mesclada",
    first_at: NOW - 5 * 60_000,
    last_at: NOW,
    count: 6,
    resolved_at: null,
  };
  const old = { ...stuck, id: 1, message: "falha antiga", count: 1, resolved_at: NOW - 6 * 60_000 };
  const v = view({
    run: run({ status: "executando", plan_version: 1 }),
    plan: { ...PLAN, state: "aprovado" },
    nodes: [node(121, "pendente"), node(122, "pendente"), node(124, "pendente")],
    events: [
      { id: 1, run_id: 7, at: NOW, kind: "cycle_failed", number: null, reason: null, message: "o motor não consegue avançar" },
    ],
    log: [stuck, old],
    cycle_error: stuck,
  });
  desktop(v);
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const banner = await within(panel).findByRole("alert", { name: "Motor travado" });
  expect(banner).toHaveTextContent("O motor não consegue avançar: transição inválida do nó #121: pendente -> mesclada");
  expect(banner).toHaveTextContent("6 vezes");
  const log = within(panel).getByRole("region", { name: "Log do motor" });
  const rows = within(log).getAllByRole("listitem");
  expect(rows).toHaveLength(2);
  expect(rows[0]).toHaveTextContent("Erro");
  expect(rows[0]).toHaveTextContent("6 vezes desde");
  expect(rows[0]).toHaveTextContent("ativo");
  expect(rows[1]).toHaveTextContent("falha antiga");
  expect(rows[1]).toHaveTextContent("resolvido às");
});

test("sem erro de ciclo: sem faixa e sem Log do motor", async () => {
  desktop(view({ run: run({ status: "executando", plan_version: 1 }), plan: { ...PLAN, state: "aprovado" } }));
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  await within(panel).findByLabelText("Estado da execução");
  expect(within(panel).queryByRole("alert", { name: "Motor travado" })).toBeNull();
  expect(within(panel).queryByRole("region", { name: "Log do motor" })).toBeNull();
});

test("planejando: plano não gravado pede decisão e não fala em sessão em andamento", async () => {
  const v = view({
    run: run({ status: "planejando" }),
    decisions: [
      {
        id: 4,
        run_id: 7,
        number: null,
        origin: "plano_falhou",
        text: "A sessão de plano terminou 2 vez(es) seguidas sem gravar o plano.",
        options: ["tentar_de_novo"],
        answer: null,
        created_at: NOW,
        answered_at: null,
        answered_by: null,
      },
    ],
  });
  const { api, user } = desktop(v);
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  expect(await within(panel).findByRole("status")).toHaveTextContent("não gravou o plano");
  const queue = within(panel).getByRole("region", { name: "Decisões pendentes" });
  expect(queue).toHaveTextContent("a sessão de plano não gravou o plano");
  expect(queue).toHaveTextContent("2 vez(es) seguidas");
  await user.click(within(queue).getByRole("button", { name: /Tentar de novo/ }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.decide")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.decide")[0].params).toEqual({ decision_id: 4, answer: "tentar_de_novo" });
  // Cancelar pede confirmação na própria tela (o window.confirm não abre no app).
  await user.click(within(panel).getByRole("button", { name: "Cancelar" }));
  const confirma = within(panel).getByRole("group", { name: "Confirmar o cancelamento da execução" });
  await user.click(within(confirma).getByRole("button", { name: "Cancelar a execução" }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.cancel")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.cancel")[0].params).toEqual({ run_id: 7 });
});

test("aprovação do plano: Cancelar com a confirmação na tela cancela a execução (#443)", async () => {
  const { api, user } = desktop(view({ run: run({ status: "aguardando_aprovacao" }), plan: PLAN }));
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  await within(panel).findByRole("button", { name: "Aprovar e executar" });
  await user.click(within(panel).getByRole("button", { name: "Cancelar" }));
  // Só pede: nada é enviado antes de confirmar.
  expect(api.hubCallsTo("hub.epic_run.cancel")).toHaveLength(0);
  const confirma = within(panel).getByRole("group", { name: "Confirmar o cancelamento da execução" });
  await user.click(within(confirma).getByRole("button", { name: "Cancelar a execução" }));
  await waitFor(() => expect(api.hubCallsTo("hub.epic_run.cancel")).toHaveLength(1));
  expect(api.hubCallsTo("hub.epic_run.cancel")[0].params).toEqual({ run_id: 7 });
});

test("aprovação: Abrir a sessão de plano vai ao terminal da sessão viva (#442)", async () => {
  const { user } = desktop(view({ run: run({ env_id: "daemon-wsl", plan_session: "s-plano" }) }));
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const open = await within(panel).findByRole("button", { name: "Abrir a sessão de plano" });
  await waitFor(() => expect(open).toBeEnabled());
  await user.click(open);
  expect(await screen.findByRole("button", { name: "Terminal", description: "1 sessão" })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("aprovação: sem a sessão de plano, sem o link; fora das conexões, desabilitado", async () => {
  const { unmount } = desktop(view());
  let panel = await screen.findByRole("region", { name: "Execução de épicos" });
  await within(panel).findByRole("button", { name: "Pedir outro plano" });
  expect(within(panel).queryByRole("button", { name: "Abrir a sessão de plano" })).toBeNull();
  unmount();
  desktop(view({ run: run({ plan_session: "s-plano" }) }));
  panel = await screen.findByRole("region", { name: "Execução de épicos" });
  expect(await within(panel).findByRole("button", { name: "Abrir a sessão de plano" })).toBeDisabled();
});

test("execução: Abrir sessão desabilitado quando o ambiente da execução não está nas conexões", async () => {
  const approved = { ...PLAN, state: "aprovado" as const };
  const nodes = [node(121, "em_execucao", { session_id: "s-121" })];
  // O ambiente da execução (`env-a`) não é o deste app (`daemon-wsl`).
  desktop(view({ run: run({ status: "executando", plan_version: 1 }), plan: approved, nodes }));
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const card = await within(panel).findByRole("article", { name: "#121" });
  expect(within(card).getByRole("button", { name: "Abrir sessão" })).toBeDisabled();
});

test("execução: Abrir sessão vai ao terminal da sessão na conexão do ambiente", async () => {
  const approved = { ...PLAN, state: "aprovado" as const };
  const v = view({
    run: run({ status: "executando", plan_version: 1, env_id: "daemon-wsl" }),
    plan: approved,
    nodes: [node(121, "em_execucao", { session_id: "s-121" })],
  });
  const { user } = desktop(v);
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const card = await within(panel).findByRole("article", { name: "#121" });
  const open = within(card).getByRole("button", { name: "Abrir sessão" });
  await waitFor(() => expect(open).toBeEnabled());
  await user.click(open);
  expect(await screen.findByRole("button", { name: "Terminal", description: "1 sessão" })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("cabeçalho: estado do ambiente da execução, com aviso quando ele está fora do ar", async () => {
  const executando = view({
    run: run({ status: "executando", plan_version: 1, env_id: "daemon-wsl" }),
    plan: { ...PLAN, state: "aprovado" },
    nodes: [node(121, "em_execucao", { session_id: "s-121" })],
  });
  const { unmount } = desktop(executando, [hubEnv({ online: true })]);
  let panel = await screen.findByRole("region", { name: "Execução de épicos" });
  const badge = await within(panel).findByLabelText("Estado do ambiente");
  await waitFor(() => expect(badge).toHaveTextContent("Conectado"));
  expect(within(panel).getByText("wsl-pc")).toBeInTheDocument();
  expect(within(panel).queryByLabelText("Ambiente fora do ar")).toBeNull();
  unmount();

  desktop(executando, [hubEnv({ online: false, last_seen_at: Date.now() - 2 * 60_000 })]);
  panel = await screen.findByRole("region", { name: "Execução de épicos" });
  await waitFor(() =>
    expect(within(panel).getByLabelText("Estado do ambiente")).toHaveTextContent("Fora do ar · último contato há 2 min"),
  );
  expect(within(panel).getByLabelText("Ambiente fora do ar")).toHaveTextContent("retomadas sozinhas");
});

test("índice e árvore do Hub: cada execução é um item que abre a própria aba", async () => {
  const outra = run({ id: 8, epic: 225, repo: "acme-api", status: "aguardando_aprovacao" });
  const cancelada = run({ id: 9, epic: 300, repo: "acme-api", status: "cancelado", ended_at: Date.now() - 60 * 60_000 });
  const a = view({ run: run({ status: "executando", plan_version: 1 }), plan: { ...PLAN, state: "aprovado" } });
  const b = view({
    run: outra,
    titles: { 225: "Runtime isolado" },
    decisions: [
      {
        id: 3,
        run_id: 8,
        number: null,
        origin: "plano_falhou",
        text: "A sessão de plano não gravou o plano.",
        options: ["tentar_de_novo"],
        answer: null,
        created_at: NOW,
        answered_at: null,
        answered_by: null,
      },
    ],
  });
  const api = new FakeDaemonApi()
    .on("dashboard.get", dashboard({ projects: [] }))
    .on("env.info", envInfo())
    .withHub("ws://mac-mini:7879/ws")
    .onHub("hub.info", hubInfo({ protocol: "1.26" }))
    .onHub("hub.status", hubStatus())
    .onHub("hub.projects.list", [hubProjectView(hubProject({ gh_owner: "acme", gh_repo: "acme-web", name: "Loja ACME" }))])
    .onHub("hub.envs.list", [hubEnv()])
    .onHub("hub.dashboard.get", HUB_DASHBOARD)
    // O índice pede o histórico (`ended_since`); a árvore, só as ativas.
    .onHub("hub.epic_run.list", (p?: { ended_since?: number }) =>
      p?.ended_since !== undefined ? [a.run, outra, cancelada] : [a.run, outra],
    )
    .onHub("hub.epic_run.status", (p: { run_id: number }) =>
      p.run_id === outra.id ? b : p.run_id === cancelada.id ? view({ run: cancelada, titles: { 300: "Épico antigo" } }) : a,
    );
  render(<App api={api} initial={{ name: "hub", section: "epic-runs" }} />);
  const user = userEvent.setup();
  // Índice: as execuções, sem o detalhe de nenhuma.
  const lista = await screen.findByRole("list", { name: "Execuções ativas" });
  expect(await within(lista).findByText("Runtime isolado")).toBeInTheDocument();
  expect(screen.queryByLabelText("Estado da execução")).toBeNull();
  // O nome do projeto no cadastro; sem cadastro, owner/repo.
  expect(within(lista).getByText("Loja ACME")).toBeInTheDocument();
  expect(within(lista).getByText("acme/acme-api")).toBeInTheDocument();
  // Histórico dos últimos 7 dias: a cancelada, fora das ativas e da árvore.
  const hist = screen.getByRole("list", { name: "Histórico de execuções" });
  expect(within(hist).getByText("Épico antigo")).toBeInTheDocument();
  expect(within(hist).getByText("Cancelado")).toBeInTheDocument();
  expect(within(hist).getByText(/cancelada há 1 h/)).toBeInTheDocument();
  expect(within(lista).queryByText("Épico antigo")).toBeNull();
  expect(screen.queryByRole("button", { name: /Épico #300/ })).toBeNull();
  // Árvore: um item por execução, abaixo de Execução de épicos.
  const item = await screen.findByRole("button", { name: /Épico #225 Runtime isolado/ });
  // Com pedido pendente, a linha pede atenção (o ponto e o texto).
  const linha = item.closest("li")!;
  await waitFor(() => expect(linha).toHaveTextContent("1 decisão pendente"));
  expect(linha.querySelector('[data-tone="attention"]')).not.toBeNull();
  expect(within(lista).getByText("1 decisão pendente")).toBeInTheDocument();
  await user.click(item);
  // A aba da execução, com o título do épico e só ela no conteúdo.
  expect(await screen.findByRole("tab", { name: /Épico #225/ })).toBeInTheDocument();
  expect(await screen.findByLabelText("Estado da execução")).toHaveTextContent("Plano aguardando sua aprovação");
});

test("integração: o PR do épico fecha as sub-issues e o épico; aguardando o seu merge", async () => {
  const v = view({
    run: run({ status: "aguardando_merge", plan_version: 1, integration_session: "s-int" }),
    epic_pr: {
      number: 140,
      work_item_id: 1,
      head: "wip/120-x",
      base: "develop",
      state: "open",
      url: "https://github.com/acme/acme-web/pull/140",
      updated_at: 1,
      head_sha: null,
    },
    plan: { ...PLAN, state: "aprovado" },
    nodes: [node(121, "mesclada"), node(122, "mesclada"), node(124, "mesclada")],
  });
  desktop(v);
  const panel = await screen.findByRole("region", { name: "Execução de épicos" });
  expect(await within(panel).findByLabelText("Estado da execução")).toHaveTextContent("Aguardando o seu merge");
  const pr = within(panel).getByRole("region", { name: "PR do épico" });
  expect(pr).toHaveTextContent("Closes #121");
  expect(pr).toHaveTextContent("Closes #124");
  expect(pr).toHaveTextContent("Closes #120");
  expect(pr).toHaveTextContent("não pede este merge");
  // O link do PR do épico, no quadro e no cabeçalho (#341).
  const link = within(pr).getByRole("link", { name: "PR #140" });
  expect(link).toHaveAttribute("href", "https://github.com/acme/acme-web/pull/140");
  expect(pr).toHaveTextContent("PR #140 aberto.");
  expect(within(panel).getByRole("link", { name: "Abrir PR #140" })).toBeInTheDocument();
  expect(within(panel).getByRole("button", { name: "Abrir sessão de integração" })).toBeInTheDocument();
});
