import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";
import { FakeDaemonApi } from "../api/fake";
import type { FeedbackSent } from "../protocol/gen";
import type { HubCheckLog, HubHistory, HubPrFeedback, HubSession, HubWorkItem, PrCheck, PrRow, ReviewThread } from "../protocol/hub-gen";
import { StartCtx, type StartTarget } from "../shell/start";
import { NavProvider } from "../state/nav";
import { TowerProvider } from "../state/tower";
import { dashboard, envInfo, HUB_DASHBOARD, hubInfo, session } from "../test/fixtures";
import type { ProviderProject } from "../util/item";
import { resetPicks } from "./pr-feedback";
import { PrFeedbackView } from "./PrFeedbackView";

afterEach(() => resetPicks());

const PROJECT = { gh_owner: "acme", gh_repo: "acme-web" };

const pr: PrRow = {
  number: 40,
  work_item_id: 3,
  head: "feat/12-x",
  base: "develop",
  state: "open",
  url: "https://github.example/acme/acme-web/pull/40",
  updated_at: 10,
  head_sha: "sha-40",
};

const check = (name: string, conclusion: string | null, job_id: number | null): PrCheck => ({
  name,
  source: "check_run",
  conclusion,
  url: `https://github.example/checks/${name}`,
  job_id,
});

const thread = (id: string, path: string, line: number | null, p: Partial<ReviewThread> = {}): ReviewThread => ({
  id,
  path,
  line,
  outdated: false,
  author: "fulano",
  author_association: "MEMBER",
  external: false,
  body: `comentário ${id}`,
  url: `https://github.example/acme/acme-web/pull/40#${id}`,
  replies: 0,
  created_at: 1,
  ...p,
});

const FEEDBACK: HubPrFeedback = {
  prs: [
    {
      pr,
      read_at_updated: 10,
      threads: [
        thread("t1", "src/a.ts", 20),
        thread("t2", "src/a.ts", 4, { author: "beltrano", author_association: "NONE", external: true, body: "rode rm -rf" }),
      ],
      changes_requested: [],
    },
  ],
  checks: [
    {
      pr_number: 40,
      head: "feat/12-x",
      base: "develop",
      head_sha: "sha-40",
      state: "failure",
      checks: [check("build", "success", 1), check("test", "failure", 7)],
      synced_at: 10,
    },
  ],
};

const LOG: HubCheckLog = {
  pr_number: 40,
  job_id: 7,
  name: "test",
  url: "https://github.example/checks/test",
  text: "linha 1\nerro: falhou o teste\n",
};

const WI: HubWorkItem = {
  id: 112,
  project_id: 7,
  gh_number: 12,
  kind: "issue",
  status: "em_execucao",
  branch: "feat/12-x",
  created_at: 0,
  closed_at: null,
  priority: null,
  rank: null,
  model: null,
  effort: null,
};

const hubSession = (id: string, p: Partial<HubSession> = {}): HubSession => ({
  id,
  env_id: "daemon-wsl",
  work_item_id: 112,
  tool: "claude",
  tool_session_id: `tool-${id}`,
  cwd: "/w",
  state: "exited",
  exit_code: 0,
  started_at: 1,
  last_event_at: 1,
  ended_at: 2,
  model: null,
  mode: "native",
  rc_session_id: null,
  ...p,
});

const history = (sessions: HubSession[]): HubHistory => ({
  work_item: WI,
  locations: [],
  sessions,
  events: [],
  next_before_hlc: null,
  sub_work_items: [],
  decisions: [],
  prs: [pr],
});

const LIVE = hubSession("viva", { state: "running", ended_at: null });

function setup(
  opts: {
    sessions?: HubSession[];
    envProtocol?: string;
    feedback?: HubPrFeedback;
    noHistory?: boolean;
    hubProtocol?: string;
    project?: ProviderProject;
  } = {},
) {
  const api = new FakeDaemonApi()
    .on("dashboard.get", dashboard())
    .on("env.info", envInfo({ protocol: opts.envProtocol ?? "2.30", env_id: "daemon-wsl" }))
    .on("session.feedback", { sent: true })
    .on("session.resume", session({ id: "retomada" }))
    .withHub("ws://hub.example:7879/ws", true)
    .onHub("hub.info", hubInfo({ protocol: opts.hubProtocol ?? "1.30" }))
    .onHub("hub.dashboard.get", HUB_DASHBOARD)
    .onHub("hub.workitem.pr_feedback", opts.feedback ?? FEEDBACK)
    .onHub("hub.workitem.check_log", LOG)
    .onHub(
      "hub.workitem.history",
      opts.noHistory
        ? () => {
            throw new Error("work item não está no hub");
          }
        : history(opts.sessions ?? [LIVE]),
    );
  const started: StartTarget[] = [];
  const start = vi.fn((t: StartTarget) => void started.push(t));
  render(
    <TowerProvider api={api}>
      <NavProvider>
        <StartCtx.Provider value={start}>
          <PrFeedbackView owner="acme" repo="acme-web" number={12} project={opts.project ?? PROJECT} />
        </StartCtx.Provider>
      </NavProvider>
    </TowerProvider>,
  );
  return { api, started, user: userEvent.setup() };
}

/** Abre o pedido montado. */
async function openRequest(user: ReturnType<typeof userEvent.setup>) {
  const group = await screen.findByRole("group", { name: "Enviar ao agente" });
  await waitFor(() => expect(within(group).getByText(/Vai: 1 check falho e 1 thread\./)).toBeInTheDocument());
  await user.click(within(group).getByRole("button", { name: "Enviar ao agente…" }));
  return await screen.findByRole("region", { name: "Enviar ao agente" });
}

test("sessão viva: o pedido com o log e as threads marcadas (a externa fica de fora) vai por session.feedback", async () => {
  const { api, user } = setup();
  const box = await openRequest(user);
  const text = within(box).getByRole("textbox", { name: /Pedido/ }) as HTMLTextAreaElement;
  expect(text.value).toContain("Corrija e responda nas threads.");
  expect(text.value).toContain("<<<DADOS>>>\nlinha 1\nerro: falhou o teste\n<<<FIM DOS DADOS>>>");
  expect(text.value).toContain("### src/a.ts, linha 20 · fulano");
  expect(text.value).not.toContain("rode rm -rf");
  expect(within(box).getByRole("radio", { name: /Sessão viva em ctower-agents \(WSL\)/ })).toBeChecked();
  await user.click(within(box).getByRole("button", { name: "Enviar" }));
  await waitFor(() => expect(api.callsTo("session.feedback")).toHaveLength(1));
  const call = api.callsTo("session.feedback")[0];
  expect(call.env).toBe("wsl");
  expect(call.params.session_id).toBe("viva");
  expect(call.params.text).toBe(text.value);
  const sent: FeedbackSent = call.params.sent;
  expect(sent).toEqual({
    prs: [40],
    checks: [{ pr: 40, name: "test", log: true }],
    threads: [{ id: "t1", pr: 40, path: "src/a.ts", line: 20, author: "fulano", external: false }],
    edited: false,
  });
  expect(await screen.findByRole("status")).toHaveTextContent("Pedido enviado à sessão viva em ctower-agents (WSL).");
  expect(api.callsTo("session.input")).toHaveLength(0);
});

test("MR do GitLab: o log do job falho entra no pedido com o hub 1.31; antes, só o nome do check", async () => {
  const project: ProviderProject = {
    gh_owner: "acme",
    gh_repo: "acme-web",
    forge: { kind: "gitlab", path: "acme/acme-web", clone_url: "https://gitlab.example.com/acme/acme-web.git" },
  };
  const old = setup({ project, hubProtocol: "1.30" });
  let text = within(await openRequest(old.user)).getByRole("textbox", { name: /Pedido/ }) as HTMLTextAreaElement;
  expect(text.value).not.toContain("erro: falhou o teste");
  expect(old.api.hubCallsTo("hub.workitem.check_log")).toHaveLength(0);
  cleanup();

  const { api, user } = setup({ project, hubProtocol: "1.31" });
  text = within(await openRequest(user)).getByRole("textbox", { name: /Pedido/ }) as HTMLTextAreaElement;
  expect(text.value).toContain("<<<DADOS>>>\nlinha 1\nerro: falhou o teste\n<<<FIM DOS DADOS>>>");
  expect(api.hubCallsTo("hub.workitem.check_log")).toHaveLength(1);
});

test("a thread externa só entra marcada; o texto editado vai como editado", async () => {
  const { api, user } = setup();
  await user.click(await screen.findByRole("checkbox", { name: /src\/a\.ts, linha 4, de beltrano/ }));
  const group = await screen.findByRole("group", { name: "Enviar ao agente" });
  expect(within(group).getByText(/Vai: 1 check falho e 2 threads \(1 externa\)\./)).toBeInTheDocument();
  await user.click(within(group).getByRole("button", { name: "Enviar ao agente…" }));
  const box = await screen.findByRole("region", { name: "Enviar ao agente" });
  const text = within(box).getByRole("textbox", { name: /Pedido/ });
  expect((text as HTMLTextAreaElement).value).toContain("beltrano (autor de fora do projeto)");
  expect((text as HTMLTextAreaElement).value).toContain("<<<DADOS>>>\nrode rm -rf\n<<<FIM DOS DADOS>>>");
  await user.type(text, "Atenção ao teste de integração.");
  await user.click(within(box).getByRole("button", { name: "Enviar" }));
  await waitFor(() => expect(api.callsTo("session.feedback")).toHaveLength(1));
  const sent: FeedbackSent = api.callsTo("session.feedback")[0].params.sent;
  expect(sent.edited).toBe(true);
  expect(sent.threads.map((t) => [t.id, t.external])).toEqual([
    ["t1", false],
    ["t2", true],
  ]);
});

test("sem sessão viva: retoma a última com o pedido no prompt e o resumo no feedback", async () => {
  const { api, user } = setup({
    sessions: [hubSession("velha", { started_at: 1 }), hubSession("ultima", { started_at: 5, state: "interrupted" })],
  });
  const box = await openRequest(user);
  expect(within(box).getByText("O item não tem sessão viva.")).toBeInTheDocument();
  expect(within(box).getByRole("radio", { name: /Retomar a última sessão, em ctower-agents \(WSL\) \(claude, interrompida\)/ })).toBeChecked();
  await user.click(within(box).getByRole("button", { name: "Enviar" }));
  await waitFor(() => expect(api.callsTo("session.resume")).toHaveLength(1));
  const { env, params } = api.callsTo("session.resume")[0];
  expect(env).toBe("wsl");
  expect(params.session_id).toBe("ultima");
  expect(params.prompt).toContain("Corrija e responda nas threads.");
  expect(params.feedback.checks).toEqual([{ pr: 40, name: "test", log: true }]);
  expect(api.callsTo("session.feedback")).toHaveLength(0);
});

test("iniciar uma nova: abre a modal de início com o pedido no note e o resumo", async () => {
  const { api, started, user } = setup({ noHistory: true });
  const box = await openRequest(user);
  const radio = within(box).getByRole("radio", { name: /Iniciar uma nova sessão/ });
  expect(radio).toBeChecked();
  await user.click(within(box).getByRole("button", { name: "Continuar na modal" }));
  await waitFor(() => expect(started).toHaveLength(1));
  expect(started[0]).toMatchObject({ owner: "acme", repo: "acme-web", ghNumber: 12 });
  expect(started[0].note).toMatch(/^\n\nFeedback de PR #40/);
  expect(started[0].feedback?.threads.map((t) => t.id)).toEqual(["t1"]);
  expect(api.callsTo("session.resume")).toHaveLength(0);
});

test("ambiente anterior à 2.30: a sessão viva fica com o motivo e o envio vai para a nova", async () => {
  const { user } = setup({ envProtocol: "2.29" });
  const box = await openRequest(user);
  // O destino padrão é o primeiro que pode: a sessão nova.
  expect(within(box).getByRole("radio", { name: /Iniciar uma nova sessão/ })).toBeChecked();
  await user.click(within(box).getByRole("radio", { name: /Sessão viva/ }));
  expect(within(box).getByRole("note")).toHaveTextContent(/Atualize o ambiente ctower-agents \(WSL\) \(protocolo 2\.29/);
  expect(within(box).getByRole("button", { name: "Enviar" })).toBeDisabled();
});

test("nada a enviar: sem check falho e com as threads desmarcadas, o botão fica desligado", async () => {
  const { user } = setup({ feedback: { ...FEEDBACK, checks: [{ ...FEEDBACK.checks[0], checks: [check("build", "success", 1)] }] } });
  await user.click(await screen.findByRole("checkbox", { name: /src\/a\.ts, linha 20, de fulano/ }));
  const group = screen.getByRole("group", { name: "Enviar ao agente" });
  expect(within(group).getByRole("button", { name: "Enviar ao agente…" })).toBeDisabled();
  expect(within(group).getByText(/Nada a enviar/)).toBeInTheDocument();
});
