// Cadastro e edição de projeto GitLab + GitLab pela UI (épico #460).
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "../App";
import { FakeDaemonApi } from "../api/fake";
import type { HubProjectView } from "../protocol/hub-gen";
import type { Connection } from "../protocol/gen";
import {
  HUB_DASHBOARD,
  NO_HEALTH,
  NO_PROPOSALS,
  dashboard,
  gitlabHubProject,
  hubAssignment,
  hubEnv,
  hubInfo,
  hubProjectView,
  hubStatus,
} from "../test/fixtures";
import type { Screen } from "../state/nav";

const GITLAB = gitlabHubProject();
const CONNECTIONS: Connection[] = [
  {
    id: 8,
    name: "gitlab-empresa",
    kind: "gitlab",
    endpoint: "gitlab.example.com",
    credential: { kind: "command", cmd: "pass show gitlab | head -1" },
    options: {},
    created_at: 1,
    updated_at: 1,
  },
];
const ASSIGNMENTS = [hubAssignment({ project_id: 9, gh_owner: "grupo/projeto", gh_repo: "app" })];

const settingsAt = (): Screen => ({
  name: "project",
  owner: "grupo/projeto",
  repo: "app",
  view: "settings",
  section: "general",
});

function setup(opts: { projects?: HubProjectView[]; protocol?: string } = {}) {
  let projects = opts.projects ?? [hubProjectView(GITLAB, ASSIGNMENTS)];
  const api = new FakeDaemonApi([{ ...FakeDaemonApi.wslEnv(), name: "WSL" }])
    .on("dashboard.get", dashboard({ projects: [] }))
    .withHub("ws://mac-mini:7879/ws", true)
    .onHub("hub.info", hubInfo({ protocol: opts.protocol ?? "1.39" }))
    .onHub("hub.status", hubStatus())
    .onHub("hub.projects.list", () => projects)
    .onHub("hub.envs.list", [hubEnv()])
    .onHub("hub.dashboard.get", HUB_DASHBOARD)
    .onHub("hub.proposals.list", NO_PROPOSALS)
    .onHub("hub.health.get", NO_HEALTH)
    .onHub("hub.secrets.list", { status: { entries: 0, store_rev: 0, recovery_configured: true }, items: [], delivery: [] })
    .onHub("hub.connections.list", CONNECTIONS);
  render(<App api={api} initial={projects.length === 0 ? { name: "project" } : settingsAt()} />);
  return { api, user: userEvent.setup(), setProjects: (p: HubProjectView[]) => (projects = p) };
}

test("cadastrar GitLab + GitLab: campos do rastreador, sem URL do GitHub, e o payload do hub", async () => {
  const { api, user, setProjects } = setup({ projects: [] });
  api.onHub("hub.projects.add", () => {
    setProjects([hubProjectView(GITLAB)]);
    return { project: GITLAB, rev: 3, reapplied: 0, restored: false };
  });
  await user.click(await screen.findByRole("button", { name: "+ Novo projeto" }));
  const form = screen.getByRole("form", { name: "Novo projeto" });
  await user.selectOptions(within(form).getByLabelText("Repositório do código-fonte"), "gitlab");
  await user.selectOptions(within(form).getByLabelText("Repositório de demandas (issues)"), "gitlab");
  expect(within(form).queryByLabelText("URL do GitHub")).not.toBeInTheDocument();
  expect(within(form).queryByText(/Combinação ainda não suportada/)).not.toBeInTheDocument();
  expect(within(form).queryByLabelText("Chave do projeto no Jira")).not.toBeInTheDocument();
  const submit = within(form).getByRole("button", { name: "Cadastrar" });
  expect(submit).toBeDisabled();
  await user.type(
    within(form).getByLabelText("URL do repositório no GitLab (HTTPS ou SSH)"),
    "https://gitlab.example.com/grupo/projeto/app.git",
  );
  await user.selectOptions(within(form).getByLabelText("Conexão do GitLab"), "8");
  expect(submit).toBeEnabled();
  // Padrões do cadastro: label de épico, mapa de labels e limite.
  expect(within(form).getByLabelText("Label de épico")).toHaveValue("epic");
  expect(within(form).getByLabelText("Mapa de labels (label=papel)")).toHaveValue("bug=bug");
  expect(within(form).getByLabelText("Limite de issues sincronizadas")).toHaveValue(100);
  const epic = within(form).getByLabelText("Label de épico");
  await user.clear(epic);
  await user.type(epic, "épico");
  const map = within(form).getByLabelText("Mapa de labels (label=papel)");
  await user.clear(map);
  await user.type(map, "bug=bug, tarefa=chore");
  await user.type(within(form).getByLabelText("Filtro do sync: labels (opcional)"), "time-a, time-a, backend");
  await user.type(within(form).getByLabelText("Filtro do sync: milestone (opcional)"), "v1.0");
  const limit = within(form).getByLabelText("Limite de issues sincronizadas");
  await user.clear(limit);
  await user.type(limit, "250");
  await user.click(submit);
  expect(await screen.findByText(/grupo\/projeto\/app cadastrado no hub\./)).toBeInTheDocument();
  expect(api.hubCallsTo("hub.projects.add")[0].params).toEqual({
    tracker: {
      kind: "gitlab",
      path: "",
      epic_label: "épico",
      label_map: { bug: "bug", tarefa: "chore" },
      labels: ["time-a", "backend"],
      milestone: "v1.0",
      max_issues: 250,
      connection: 8,
    },
    forge: { kind: "gitlab", clone_url: "https://gitlab.example.com/grupo/projeto/app.git", connection: 8 },
  });
}, 15_000);

test("cadastro GitLab + GitLab recusa papel de label inválido antes de chamar o hub", async () => {
  const { api, user } = setup({ projects: [] });
  await user.click(await screen.findByRole("button", { name: "+ Novo projeto" }));
  const form = screen.getByRole("form", { name: "Novo projeto" });
  await user.selectOptions(within(form).getByLabelText("Repositório do código-fonte"), "gitlab");
  await user.selectOptions(within(form).getByLabelText("Repositório de demandas (issues)"), "gitlab");
  await user.type(
    within(form).getByLabelText("URL do repositório no GitLab (HTTPS ou SSH)"),
    "https://gitlab.example.com/grupo/projeto/app.git",
  );
  await user.selectOptions(within(form).getByLabelText("Conexão do GitLab"), "8");
  const map = within(form).getByLabelText("Mapa de labels (label=papel)");
  await user.clear(map);
  await user.type(map, "bug=epic");
  await user.click(within(form).getByRole("button", { name: "Cadastrar" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(/mapa de labels: "bug=epic"/);
  expect(api.hubCallsTo("hub.projects.add")).toHaveLength(0);
});

test("hub anterior ao protocolo 1.39: issues no GitLab desabilitadas no cadastro, com aviso", async () => {
  const { user } = setup({ projects: [], protocol: "1.38" });
  await user.click(await screen.findByRole("button", { name: "+ Novo projeto" }));
  const form = screen.getByRole("form", { name: "Novo projeto" });
  const issues = within(form).getByLabelText("Repositório de demandas (issues)");
  await waitFor(() => expect(within(issues).getByRole("option", { name: "GitLab" })).toBeDisabled());
  // O Jira + GitLab segue disponível.
  expect(within(issues).getByRole("option", { name: "Jira" })).toBeEnabled();
  await user.selectOptions(within(form).getByLabelText("Repositório do código-fonte"), "gitlab");
  expect(form).toHaveTextContent("Issues no GitLab pedem o hub 1.39+ (este é o 1.38).");
});

test("editar projeto GitLab: mostra o rastreador e só envia o que mudou", async () => {
  const { api, user } = setup();
  api.onHub("hub.projects.update", GITLAB);
  const g = await screen.findByRole("group", { name: "Geral" });
  expect(g).toHaveTextContent(/GitLab\s*https:\/\/gitlab\.example\.com\/grupo\/projeto\/app\.git/);
  expect(g).toHaveTextContent(/issues com a label epic/);
  expect(g).toHaveTextContent(/Mapa de labels: bug=bug/);
  expect(g).toHaveTextContent(/Filtro do sync\s*todas as issues/);
  expect(within(g).queryByText("Conexão do GitHub")).not.toBeInTheDocument();
  await user.click(within(g).getByRole("button", { name: /^Editar/ }));
  const form = within(g).getByRole("form", { name: "Editar app" });
  // O tipo não muda na edição.
  expect(within(form).getByLabelText("Repositório do código-fonte")).toBeDisabled();
  expect(within(form).getByLabelText("Repositório de demandas (issues)")).toBeDisabled();
  expect(within(form).getByLabelText("Label de épico")).toHaveValue("epic");
  expect(within(form).getByLabelText("Conexão do GitLab")).toHaveValue("8");
  // Sem mudança, não chama o hub.
  await user.click(within(form).getByRole("button", { name: "Salvar projeto" }));
  expect(api.hubCallsTo("hub.projects.update")).toHaveLength(0);
  await user.click(within(g).getByRole("button", { name: /^Editar/ }));
  const form2 = within(g).getByRole("form", { name: "Editar app" });
  await user.type(within(form2).getByLabelText("Filtro do sync: milestone (opcional)"), "v2");
  await user.click(within(form2).getByRole("button", { name: "Salvar projeto" }));
  await waitFor(() => expect(api.hubCallsTo("hub.projects.update")).toHaveLength(1));
  expect(api.hubCallsTo("hub.projects.update")[0].params).toEqual({
    owner: "grupo/projeto",
    repo: "app",
    tracker: {
      kind: "gitlab",
      path: "grupo/projeto/app",
      epic_label: "epic",
      label_map: { bug: "bug" },
      labels: [],
      milestone: "v2",
      max_issues: 100,
      connection: 8,
    },
    forge: { kind: "gitlab", clone_url: "https://gitlab.example.com/grupo/projeto/app.git", connection: 8 },
  });
});

test("Configurações › Repositório e rastreador do projeto GitLab não mostra o cartão do GitHub", async () => {
  const { user } = setup();
  const nav = await screen.findByRole("navigation", { name: "Seções das configurações do projeto" });
  await user.click(within(nav).getByRole("button", { name: "Repositório e rastreador" }));
  const g = await screen.findByRole("group", { name: "Repositório e rastreador" });
  expect(within(g).getByRole("heading", { name: "GitLab" })).toBeInTheDocument();
  expect(within(g).queryByText(/github\.com/)).not.toBeInTheDocument();
});
