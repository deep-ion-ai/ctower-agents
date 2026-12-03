// Detalhe do ambiente (#23): tudo sobre um ambiente numa tela, e os outros
// lugares (Sala de controle, Configurações › Conexões, Hub › Ambientes,
// Manutenção › Atualizações) como atalhos para ele.
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "../App";
import { FakeDaemonApi } from "../api/fake";
import { ApiError, RPC_CODES } from "../api/errors";
import type { EnvInfo } from "../protocol/gen";
import type { Screen } from "../state/nav";
import {
  HUB_CONFIG_UNLINKED,
  HUB_DASHBOARD,
  NO_HEALTH,
  NO_PROPOSALS,
  RC_AVAILABLE,
  dashboard,
  envResources,
  hubAssignment,
  hubEnv,
  hubInfo,
  hubProject,
  hubProjectView,
  hubStatus,
} from "../test/fixtures";
import { webApi } from "../test/web";
import { envAt } from "./sections";
import { openHealth } from "../test/control-room";

const NOW = Date.now();

function info(p: Partial<EnvInfo> = {}): EnvInfo {
  return {
    protocol: "2.0",
    capabilities: ["version-handshake"],
    version: "0.3.0",
    hostname: "notebook",
    worktrees_root: "/home/u/worktrees",
    env_id: "daemon-wsl",
    env_name: "wsl-pc",
    hub_sync: {
      pending: 2,
      oldest_pending_at: NOW,
      last_attempt_at: NOW,
      last_ok_at: NOW - 60_000,
      last_error: null,
      failures: 0,
      syncing: false,
      prune: { retention_days: 30, pruned_work_items: 0, last_run_at: null, last_pruned: 0, last_error: null },
    },
    hub_config: { ...HUB_CONFIG_UNLINKED, linked: true, config_rev: 7, pulled_at: NOW - 60_000 },
    commit: "abcdef0123",
    update: null,
    remote_control: RC_AVAILABLE,
    docs: { root: null, reachable: false },
    ...p,
  };
}

function setup(initial?: Screen, p: Partial<EnvInfo> = {}) {
  const api = new FakeDaemonApi([{ ...FakeDaemonApi.wslEnv(), name: "wsl" }])
    .on("dashboard.get", dashboard({ projects: [] }))
    .on("env.info", info(p))
    .on("env.config.get", [])
    .withHub()
    .onHub("hub.info", hubInfo())
    .onHub("hub.status", hubStatus())
    .onHub("hub.projects.list", [hubProjectView(hubProject(), [hubAssignment()])])
    .onHub("hub.envs.list", [hubEnv({ cleanup: { items: 3, bytes: 2048, checked_at: NOW - 60_000 } })])
    .onHub("hub.dashboard.get", HUB_DASHBOARD)
    .onHub("hub.proposals.list", NO_PROPOSALS)
    .onHub("hub.health.get", NO_HEALTH);
  render(<App api={api} initial={initial} />);
  return { api, user: userEvent.setup() };
}

const sections = () => screen.getByRole("navigation", { name: "Seções do ambiente" });
const body = (name: string) => screen.getByRole("group", { name });
const findBody = (name: string) => screen.findByRole("group", { name });

test("Sala de controle: a linha do ambiente abre o detalhe; o envio ao hub segue na linha", async () => {
  const { user } = setup();
  const side = await openHealth();
  // "Enviar ao hub" (#21) fica fora do botão da linha.
  expect(await within(side).findByRole("button", { name: "Enviar ao hub o estado de wsl" })).toBeInTheDocument();
  await user.click(await within(side).findByRole("button", { name: /^wsl conectado/ }));
  expect(await screen.findByRole("tab", { name: /^wsl/, selected: true })).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 1, name: "wsl" })).toBeInTheDocument();
  expect(within(sections()).getAllByRole("button").map((b) => b.textContent)).toEqual([
    "Conexão",
    "Recursos",
    "Hub",
    "Projetos atribuídos",
    "Atualização",
    "Configuração do daemon",
    "Limpeza",
  ]);
  // Conexão: a linha de Configurações › Conexões, só deste ambiente, e o daemon.
  const conn = body("Conexão");
  expect(within(conn).getByRole("button", { name: "Editar wsl" })).toBeInTheDocument();
  expect(within(conn).queryByRole("button", { name: "+ Adicionar ambiente" })).not.toBeInTheDocument();
  expect(await within(conn).findByText("0.3.0 · abcdef0 · protocolo 2.0")).toBeInTheDocument();
});

test("Hub: ligação, envio com 'Enviar ao hub', o que o hub sabe e a ajuda da CLI", async () => {
  setup(envAt("wsl", "hub"));
  const hub = await findBody("Hub");
  expect(await within(hub).findByText(/configuração rev 7/)).toBeInTheDocument();
  expect(within(hub).getByText(/2 pendente\(s\) · último envio/)).toBeInTheDocument();
  expect(within(hub).getByRole("button", { name: "Enviar ao hub o estado de wsl" })).toBeInTheDocument();
  expect(await within(hub).findByText("wsl-pc")).toBeInTheDocument();
  expect(within(hub).getByText(/sem token de agente/)).toBeInTheDocument();
  expect(within(hub).getByText("ctower hub set-agent-token")).toBeInTheDocument();
  expect(within(hub).getByText("cthubd add-env wsl-pc | ctower hub set-token")).toBeInTheDocument();
});

test("Projetos atribuídos: a atribuição do hub leva às Configurações do projeto", async () => {
  const { user } = setup(envAt("wsl", "projects"));
  const list = await screen.findByRole("list", { name: "Projetos atribuídos a wsl" });
  expect(within(list).getByText("aplicada")).toBeInTheDocument();
  await user.click(within(list).getByRole("button", { name: "deep-ion-ai/ctower-agents" }));
  expect(await screen.findByRole("tab", { name: /ctower-agents · Configurações › Ambientes e atribuições/, selected: true })).toBeInTheDocument();
});

test("Limpeza: o resumo do hub e o atalho para Manutenção › Limpeza deste ambiente", async () => {
  const { user } = setup(envAt("wsl", "cleanup"));
  const c = await findBody("Limpeza");
  expect(await within(c).findByText(/3 pendente\(s\) · 2,0 KB/)).toBeInTheDocument();
  await user.click(within(c).getByRole("button", { name: "Abrir a limpeza de wsl ›" }));
  expect(await screen.findByRole("tab", { name: "Manutenção · Limpeza", selected: true })).toBeInTheDocument();
});

test("Atualização: só este ambiente, com canal e Reverter das Configurações", async () => {
  setup(envAt("wsl", "update"));
  const u = await findBody("Atualização");
  expect(await within(u).findByRole("rowgroup", { name: "Atualização de wsl" })).toBeInTheDocument();
  expect(within(u).queryByRole("button", { name: "Atualizar todos" })).not.toBeInTheDocument();
  expect(within(u).getByText("Reverter", { selector: "b" })).toBeInTheDocument();
  expect(within(u).queryByText("Versão e atualização", { selector: "b" })).not.toBeInTheDocument();
});

test("atalhos: Configurações › Conexões e Manutenção › Atualizações levam ao detalhe", async () => {
  const { user } = setup({ name: "settings", section: "connections" });
  await user.click(await screen.findByRole("button", { name: "Detalhes de wsl" }));
  expect(await screen.findByRole("heading", { level: 1, name: "wsl" })).toBeInTheDocument();

  await user.click(screen.getByRole("button", { name: "Configuração do daemon" }));
  expect(await screen.findByRole("tab", { name: "wsl · Configuração do daemon", selected: true })).toBeInTheDocument();
  expect(within(body("Configuração do daemon")).getByText("Comando de credencial deste ambiente", { selector: "b" })).toBeInTheDocument();
});

test("Hub › Ambientes: o nome leva ao detalhe, na seção Hub", async () => {
  const { user } = setup({ name: "hub", section: "envs" });
  await user.click(await screen.findByRole("button", { name: "wsl-pc" }));
  expect(await screen.findByRole("tab", { name: "wsl · Hub", selected: true })).toBeInTheDocument();
});

test("índice e ambiente desconhecido", async () => {
  const { user } = setup({ name: "env" });
  expect(await screen.findByRole("heading", { level: 1, name: "Ambientes" })).toBeInTheDocument();
  await user.click(within(screen.getByRole("list", { name: "Ambientes" })).getByRole("button", { name: "wsl" }));
  expect(await screen.findByRole("heading", { level: 1, name: "wsl" })).toBeInTheDocument();
  render(<App api={new FakeDaemonApi()} initial={envAt("sumiu")} />);
  expect(await screen.findByText("Este ambiente não está (mais) neste app.")).toBeInTheDocument();
});

test("web: Atualização, Configuração e Limpeza desabilitadas com o motivo (#26); a conexão não se edita", async () => {
  const api = webApi().onHub("hub.envs.list", [hubEnv()]);
  render(<App api={api} initial={envAt("daemon-wsl", "cleanup")} />);
  await waitFor(() => expect(within(sections()).getAllByRole("button")).toHaveLength(7));
  for (const s of ["Atualização", "Configuração do daemon", "Limpeza"]) {
    const b = within(sections()).getByRole("button", { name: s });
    expect(b).toBeDisabled();
    expect(b).toHaveAccessibleDescription("Atualização, configuração do daemon e limpeza no app desktop");
  }
  for (const s of ["Conexão", "Recursos", "Hub", "Projetos atribuídos"]) expect(within(sections()).getByRole("button", { name: s })).toBeEnabled();
  // A seção do desktop pedida cai em Conexão.
  expect(within(body("Conexão")).getByText(/se edita no app desktop/)).toBeInTheDocument();
});

const RESOURCES_CAPS = { capabilities: ["version-handshake", "resources"] };

test("Recursos: sistema com o aviso do WSL, CPU, memória, discos com tom, uso pelo CT e sessões pela memória", async () => {
  const { api, user } = setup(envAt("wsl", "resources"), RESOURCES_CAPS);
  api.on("env.resources", envResources());
  const r = await findBody("Recursos");
  expect(await within(r).findByText("Linux (Ubuntu 24.04)")).toBeInTheDocument();
  expect(within(r).getByRole("note")).toHaveTextContent("Máquina virtual do WSL");
  expect(within(r).getByText("3 d 4 h")).toBeInTheDocument();
  expect(within(r).getByText("0,52 · 0,61 · 0,70")).toBeInTheDocument();
  expect(within(r).getByRole("meter", { name: "Uso da CPU" })).toHaveAttribute("aria-valuenow", "37");
  expect(within(r).getByRole("meter", { name: "Memória usada" })).toHaveAttribute("aria-valuetext", "6,0 GB de 16,0 GB (38%)");
  expect(within(r).getByRole("meter", { name: "Swap" })).toHaveAttribute("aria-valuetext", "1,0 GB de 4,0 GB");
  // Disco: o volume quase cheio em crítico, com os papéis; a raiz sem tom.
  const home = within(r).getByRole("meter", { name: "/home" });
  expect(home).toHaveAttribute("aria-valuetext", "3,0 GB livres de 100,0 GB (3,0%) · crítico");
  expect(home).toHaveAttribute("aria-valuenow", "97");
  expect(within(r).getByRole("meter", { name: "/" })).toHaveAttribute("aria-valuetext", "300,0 GB livres de 500,0 GB (60%)");
  expect(within(r).getAllByText("worktrees", { selector: ".badge" })).toHaveLength(1);
  expect(within(r).getByText("raiz", { selector: ".badge" })).toBeInTheDocument();
  // Uso pelo Control Tower, com a idade pelo relógio do ambiente.
  expect(within(r).getByText("7,5 GB")).toBeInTheDocument();
  expect(within(r).getByText("Medido há 3 min.")).toBeInTheDocument();
  // Sessões: a maior primeiro; a sem PTY no fim, sem números.
  const table = within(r).getByRole("table", { name: "Sessões · 3" });
  const [, ...rows] = within(table).getAllByRole("row");
  expect(rows.map((x) => within(x).getAllByRole("button")[0].textContent)).toEqual([
    "acme-web #40",
    "acme-web #31",
    "acme-api ACME-123",
  ]);
  expect(rows[0]).toHaveTextContent("140,0%");
  expect(rows[0]).toHaveTextContent("2,0 GB");
  expect(rows[2]).toHaveTextContent("sem PTY");
  // A Limpeza e a sessão.
  await user.click(within(r).getByRole("button", { name: "Abrir a limpeza de wsl ›" }));
  expect(await screen.findByRole("tab", { name: "Manutenção · Limpeza", selected: true })).toBeInTheDocument();
});

test("Recursos: a sessão abre o terminal dela", async () => {
  const { api, user } = setup(envAt("wsl", "resources"), RESOURCES_CAPS);
  api.on("env.resources", envResources());
  const r = await findBody("Recursos");
  await user.click(await within(r).findByRole("button", { name: "acme-web #40" }));
  await waitFor(() => expect(api.attached.has("s-grande")).toBe(true));
  expect(screen.queryByRole("group", { name: "Recursos" })).not.toBeInTheDocument();
});

test("Recursos: antes da primeira medição do uso pelo CT, a explicação", async () => {
  const { api } = setup(envAt("wsl", "resources"), RESOURCES_CAPS);
  api.on("env.resources", envResources({ ct_usage: null, sessions: [] }));
  const r = await findBody("Recursos");
  expect(await within(r).findByText(/Ainda não medido/)).toBeInTheDocument();
  expect(within(r).getByText("Nenhuma sessão viva.")).toBeInTheDocument();
});

test("Recursos: ambiente sem a capability pede a atualização, sem chamar o env.resources", async () => {
  const { api, user } = setup(envAt("wsl", "resources"));
  const r = await findBody("Recursos");
  expect(await within(r).findByText(/atualize o ambiente para ver os recursos/)).toBeInTheDocument();
  expect(api.callsTo("env.resources")).toHaveLength(0);
  await user.click(within(r).getByRole("button", { name: "Ir para Atualização ›" }));
  expect(await screen.findByRole("tab", { name: "wsl · Atualização", selected: true })).toBeInTheDocument();
});

test("Recursos: relê enquanto visível e para com a janela fora de vista", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  let visibility: DocumentVisibilityState = "visible";
  const spy = vi.spyOn(document, "visibilityState", "get").mockImplementation(() => visibility);
  try {
    const { api } = setup(envAt("wsl", "resources"), RESOURCES_CAPS);
    api.on("env.resources", envResources());
    await findBody("Recursos");
    await waitFor(() => expect(api.callsTo("env.resources").length).toBeGreaterThanOrEqual(1));
    const first = api.callsTo("env.resources").length;
    await act(() => vi.advanceTimersByTimeAsync(5_000));
    expect(api.callsTo("env.resources").length).toBe(first + 1);
    visibility = "hidden";
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(api.callsTo("env.resources").length).toBe(first + 1);
  } finally {
    spy.mockRestore();
    vi.useRealTimers();
  }
});

test("web: Recursos pelo hub.env.call; ambiente antigo pede a atualização no desktop", async () => {
  const api = webApi().onHub("hub.envs.list", [hubEnv({ online: true })]).on("env.resources", envResources());
  render(<App api={api} initial={envAt("daemon-wsl", "resources")} />);
  const r = await findBody("Recursos");
  expect(await within(r).findByRole("meter", { name: "/home" })).toBeInTheDocument();
  expect(within(r).getByText("A limpeza fica no app desktop.")).toBeInTheDocument();
  expect(within(r).queryByRole("button", { name: /Abrir a limpeza/ })).not.toBeInTheDocument();
});

test("web: ambiente sem o env.resources (método desconhecido) pede a atualização", async () => {
  const api = webApi()
    .onHub("hub.envs.list", [hubEnv({ online: true })])
    .on("env.resources", () => {
      throw new ApiError("método desconhecido: env.resources", RPC_CODES.METHOD_NOT_FOUND);
    });
  render(<App api={api} initial={envAt("daemon-wsl", "resources")} />);
  const r = await findBody("Recursos");
  expect(await within(r).findByText(/atualize o ambiente para ver os recursos/)).toBeInTheDocument();
  expect(within(r).getByText("A atualização fica no app desktop.")).toBeInTheDocument();
});
