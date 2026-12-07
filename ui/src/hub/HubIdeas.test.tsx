import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "../App";
import { FakeDaemonApi } from "../api/fake";
import type { HubIdea, HubIdeas } from "../protocol/hub-gen";
import { HUB_DASHBOARD, NO_HEALTH, NO_PROPOSALS, dashboard, hubInfo, hubStatus } from "../test/fixtures";

const idea = (p: Partial<HubIdea> = {}): HubIdea => ({
  id: 1,
  owner: "acme",
  repo: "acme-web",
  number: 7,
  title: "Modo escuro",
  url: "https://github.com/acme/acme-web/discussions/7",
  author: "fulano",
  excerpt: "Falta um tema escuro.",
  votes: 5,
  comments: 1,
  created_at: Date.now(),
  state: "pendente",
  issue_number: null,
  issue_url: null,
  decision_note: null,
  decided_at: null,
  incomplete: false,
  error: null,
  ...p,
});

function setup(list: () => HubIdeas, protocol = "1.38") {
  const api = new FakeDaemonApi([])
    .on("dashboard.get", dashboard({ projects: [] }))
    .withHub("ws://hub.example.com:7879/ws", true)
    .onHub("hub.info", hubInfo({ protocol }))
    .onHub("hub.status", hubStatus())
    .onHub("hub.projects.list", [])
    .onHub("hub.envs.list", [])
    .onHub("hub.dashboard.get", HUB_DASHBOARD)
    .onHub("hub.health.get", NO_HEALTH)
    .onHub("hub.proposals.list", NO_PROPOSALS)
    .onHub("hub.ideas.list", list)
    .onHub("hub.ideas.get", { title: "Modo escuro", body: "Texto inteiro", label: "aprovada" });
  render(<App api={api} initial={{ name: "hub", section: "proposals" }} />);
  return { api, user: userEvent.setup() };
}

it("aprovar cria a issue com o título e o corpo editados", async () => {
  let ideas = [idea()];
  const { api, user } = setup(() => ({ ideas, sources: [] }));
  api.onHub("hub.ideas.decide", () => {
    ideas = [idea({ state: "aprovada", issue_number: 90, issue_url: "https://github.com/acme/acme-web/issues/90" })];
    return ideas[0];
  });
  const row = await screen.findByRole("listitem", { name: "Ideia #7" });
  expect(row).toHaveTextContent("5 votos · 1 comentário");
  await user.click(within(row).getByRole("button", { name: "Aprovar a ideia #7" }));
  const title = await screen.findByLabelText("Título da issue");
  expect(screen.getByLabelText("Corpo da issue")).toHaveValue("Texto inteiro");
  await user.clear(title);
  await user.type(title, "Tema escuro");
  await user.click(screen.getByRole("button", { name: "Criar a issue" }));
  expect(await screen.findByText("Ideia aprovada: issue #90 criada.")).toBeInTheDocument();
  expect(api.hubCallsTo("hub.ideas.decide").map((c) => c.params)).toEqual([
    { id: 1, approve: true, title: "Tema escuro", body: "Texto inteiro" },
  ]);
  expect(screen.getByText("Nenhuma ideia a decidir.")).toBeInTheDocument();
});

it("rejeitar exige o motivo", async () => {
  const { api, user } = setup(() => ({ ideas: [idea()], sources: [] }));
  api.onHub("hub.ideas.decide", idea({ state: "rejeitada" }));
  await user.click(await screen.findByRole("button", { name: "Rejeitar a ideia #7" }));
  const send = screen.getByRole("button", { name: "Comentar e fechar" });
  expect(send).toBeDisabled();
  await user.type(screen.getByLabelText(/^Motivo/), "Fora do escopo.");
  await user.click(send);
  await waitFor(() =>
    expect(api.hubCallsTo("hub.ideas.decide").map((c) => c.params)).toEqual([
      { id: 1, approve: false, note: "Fora do escopo." },
    ]),
  );
});

it("sem escrita no token, as ações ficam desabilitadas com o motivo", async () => {
  setup(() => ({
    ideas: [idea()],
    sources: [{ owner: "acme", repo: "acme-web", blocked: "o token não tem o escopo repo", error: null }],
  }));
  const approve = await screen.findByRole("button", { name: "Aprovar a ideia #7" });
  expect(approve).toBeDisabled();
  expect(approve).toHaveAccessibleDescription(/o token não tem o escopo repo/);
  expect(screen.getByRole("button", { name: "Rejeitar a ideia #7" })).toBeDisabled();
});

it("a decisão incompleta é completada sem pedir o texto de novo", async () => {
  const half = idea({ state: "aprovada", issue_number: 90, incomplete: true, error: "o comentário não foi publicado" });
  const { api, user } = setup(() => ({ ideas: [half], sources: [] }));
  api.onHub("hub.ideas.decide", { ...half, incomplete: false, error: null });
  await user.click(await screen.findByRole("button", { name: "Completar a ideia #7" }));
  await waitFor(() =>
    expect(api.hubCallsTo("hub.ideas.decide").map((c) => c.params)).toEqual([{ id: 1, approve: true }]),
  );
});

it("hub anterior ao 1.38 não mostra as ideias", async () => {
  const { api } = setup(() => ({ ideas: [idea()], sources: [] }), "1.37");
  expect(await screen.findByText("Nenhuma proposta pendente.")).toBeInTheDocument();
  expect(screen.queryByText("Ideias das Discussions")).not.toBeInTheDocument();
  expect(api.hubCallsTo("hub.ideas.list")).toHaveLength(0);
});
