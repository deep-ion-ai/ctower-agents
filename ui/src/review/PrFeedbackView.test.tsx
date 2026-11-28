import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test } from "vitest";
import { FakeDaemonApi } from "../api/fake";
import type { HubCheckLog, HubPrFeedback, PrCheck, PrRow, ReviewThread } from "../protocol/hub-gen";
import { NavProvider } from "../state/nav";
import { TowerProvider } from "../state/tower";
import { dashboard, HUB_DASHBOARD, hubInfo } from "../test/fixtures";
import {
  checkState,
  checksText,
  feedbackKey,
  groupThreads,
  pickedThreads,
  resetPicks,
  sortChecks,
} from "./pr-feedback";
import { PrFeedbackView } from "./PrFeedbackView";
import type { ProviderProject } from "../util/item";

afterEach(() => resetPicks());

const PROJECT = { gh_owner: "acme", gh_repo: "acme-web" };
const KEY = feedbackKey("acme", "acme-web", 12);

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

const check = (name: string, conclusion: string | null, job_id: number | null, p: Partial<PrCheck> = {}): PrCheck => ({
  name,
  source: "check_run",
  conclusion,
  url: `https://github.example/checks/${name}`,
  job_id,
  ...p,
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

const THREADS = [
  thread("t3", "src/b.ts", 9),
  thread("t1", "src/a.ts", 20),
  thread("t2", "src/a.ts", 4, { author: "beltrano", author_association: "NONE", external: true, body: "faça X" }),
];

const FEEDBACK: HubPrFeedback = {
  prs: [{ pr, read_at_updated: 10, threads: THREADS, changes_requested: [] }],
  checks: [
    {
      pr_number: 40,
      head: "feat/12-x",
      base: "develop",
      head_sha: "sha-40",
      state: "failure",
      checks: [
        check("build", "success", 1),
        check("test", "failure", 7),
        check("deploy-preview", "failure", null, { source: "status" }),
      ],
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

function setup(
  opts: {
    protocol?: string;
    web?: boolean;
    feedback?: HubPrFeedback;
    log?: HubCheckLog | (() => never);
    project?: ProviderProject;
  } = {},
) {
  const api = new FakeDaemonApi().on("dashboard.get", dashboard()).withHub("ws://hub.example:7879/ws", true);
  if (opts.web) api.asWeb();
  api
    .onHub("hub.info", hubInfo({ protocol: opts.protocol ?? "1.30" }))
    .onHub("hub.dashboard.get", HUB_DASHBOARD)
    .onHub("hub.workitem.pr_feedback", opts.feedback ?? FEEDBACK)
    .onHub("hub.workitem.check_log", opts.log ?? LOG);
  render(
    <TowerProvider api={api}>
      <NavProvider>
        <PrFeedbackView owner="acme" repo="acme-web" number={12} project={opts.project ?? PROJECT} />
      </NavProvider>
    </TowerProvider>,
  );
  return { api, user: userEvent.setup() };
}

test("situação de cada check e o resumo, como no Rust", () => {
  expect(checkState({ conclusion: null })).toBe("pending");
  expect(checkState({ conclusion: "stale" })).toBe("pending");
  expect(checkState({ conclusion: "skipped" })).toBe("success");
  expect(checkState({ conclusion: "timed_out" })).toBe("failure");
  expect(checksText({ checks: [] })).toBe("sem checks");
  expect(checksText(FEEDBACK.checks[0])).toBe("3 checks, 2 falharam");
  expect(checksText({ checks: [check("a", "success", 1), check("b", null, 2)] })).toBe("2 checks, 1 em andamento");
  expect(checksText({ checks: [check("a", "success", 1)] })).toBe("1 check, passou");
  expect(sortChecks(FEEDBACK.checks[0].checks).map((c) => c.name)).toEqual(["test", "deploy-preview", "build"]);
});

test("threads agrupadas por arquivo, pela linha; externas desmarcadas por padrão", () => {
  const g = groupThreads(THREADS);
  expect(g.map((x) => x.path)).toEqual(["src/a.ts", "src/b.ts"]);
  expect(g[0].threads.map((t) => t.id)).toEqual(["t2", "t1"]);
  expect(pickedThreads(KEY, THREADS).map((t) => t.id)).toEqual(["t3", "t1"]);
});

test("checks do PR com a situação; o log do falho só é buscado ao pedir e some ao ocultar", async () => {
  const { api, user } = setup();
  const checks = await screen.findByRole("group", { name: "Checks do PR #40" });
  expect(within(checks).getByText(/3 checks, 2 falharam/)).toBeInTheDocument();
  const items = within(checks).getAllByRole("listitem");
  expect(items.map((li) => li.querySelector(".pf-name")?.textContent)).toEqual(["test", "deploy-preview", "build"]);
  expect(within(items[0]).getByText("falhou")).toBeInTheDocument();
  expect(within(items[2]).getByText("passou")).toBeInTheDocument();
  // Nada de log antes de pedir.
  expect(api.hubCallsTo("hub.workitem.check_log")).toHaveLength(0);
  await user.click(within(items[0]).getByRole("button", { name: "Ver log" }));
  const region = await screen.findByRole("region", { name: "Log de test" });
  expect(await within(region).findByText(/erro: falhou o teste/)).toBeInTheDocument();
  expect(api.hubCallsTo("hub.workitem.check_log")[0].params).toEqual({
    owner: "acme",
    repo: "acme-web",
    number: 12,
    job_id: 7,
  });
  await user.click(within(items[0]).getByRole("button", { name: "Ocultar log" }));
  expect(screen.queryByRole("region", { name: "Log de test" })).not.toBeInTheDocument();
  // Mostrar de novo usa o já lido; "Ler de novo" relê.
  await user.click(within(items[0]).getByRole("button", { name: "Ver log" }));
  expect(api.hubCallsTo("hub.workitem.check_log")).toHaveLength(1);
  await user.click(within(screen.getByRole("region", { name: "Log de test" })).getByRole("button", { name: "Ler de novo" }));
  await waitFor(() => expect(api.hubCallsTo("hub.workitem.check_log")).toHaveLength(2));
  // Commit status falho (sem job do Actions): só o link da página do check.
  expect(within(items[1]).queryByRole("button", { name: "Ver log" })).not.toBeInTheDocument();
  await user.click(within(items[1]).getByRole("button", { name: "Abrir deploy-preview no GitHub" }));
  expect(api.opened).toContain("https://github.example/checks/deploy-preview");
});

test("log que sumiu do GitHub: aviso, sem erro", async () => {
  const { user } = setup({ log: { ...LOG, text: null } });
  const checks = await screen.findByRole("group", { name: "Checks do PR #40" });
  await user.click(within(checks).getByRole("button", { name: "Ver log" }));
  expect(await screen.findByText(/O log não existe mais no GitHub/)).toBeInTheDocument();
});

test("MR do GitLab: o log do job vem do hub 1.31; antes, só o link; discussão geral sem arquivo", async () => {
  const project: ProviderProject = {
    gh_owner: "acme",
    gh_repo: "acme-web",
    forge: { kind: "gitlab", path: "acme/acme-web", clone_url: "https://gitlab.example.com/acme/acme-web.git" },
  };
  const general: ReviewThread = { ...THREADS[0], id: "g1", path: "", line: null, author: "fulano", external: false };
  const feedback: HubPrFeedback = {
    ...FEEDBACK,
    prs: [{ ...FEEDBACK.prs[0], threads: [...FEEDBACK.prs[0].threads, general] }],
  };
  const old = setup({ project, protocol: "1.30", feedback });
  const checks = await screen.findByRole("group", { name: "Checks do MR !40" });
  expect(within(checks).queryByRole("button", { name: "Ver log" })).not.toBeInTheDocument();
  expect(within(checks).getAllByRole("button", { name: /no GitLab/ }).length).toBeGreaterThan(0);
  const box = screen.getByRole("group", { name: "Threads não resolvidas do MR !40" });
  const legends = within(box)
    .getAllByRole("group")
    .map((f) => f.querySelector("legend")?.textContent);
  expect(legends).toContain("(comentários gerais do MR)");
  expect(within(box).getByRole("checkbox", { name: /, geral, de fulano/ })).toBeInTheDocument();
  expect(old.api.hubCallsTo("hub.workitem.check_log")).toHaveLength(0);
  cleanup();

  const { api, user } = setup({ project, protocol: "1.31", feedback });
  const c = await screen.findByRole("group", { name: "Checks do MR !40" });
  await user.click(within(c).getAllByRole("button", { name: "Ver log" })[0]);
  expect(await screen.findByText(/erro: falhou o teste/)).toBeInTheDocument();
  expect(api.hubCallsTo("hub.workitem.check_log")).toHaveLength(1);
});

test("threads não resolvidas por arquivo, com a caixa do envio (externa desmarcada)", async () => {
  const { user } = setup();
  const box = await screen.findByRole("group", { name: "Threads não resolvidas do PR #40" });
  const files = within(box).getAllByRole("group");
  expect(files.map((f) => f.querySelector("legend")?.textContent)).toEqual(["src/a.ts", "src/b.ts"]);
  const ext = within(files[0]).getByRole("checkbox", { name: /src\/a\.ts, linha 4, de beltrano/ });
  const own = within(files[0]).getByRole("checkbox", { name: /src\/a\.ts, linha 20, de fulano/ });
  expect(ext).not.toBeChecked();
  expect(own).toBeChecked();
  expect(within(files[0]).getByText("externo")).toBeInTheDocument();
  await user.click(ext);
  await user.click(own);
  expect(ext).toBeChecked();
  expect(own).not.toBeChecked();
  expect(pickedThreads(KEY, THREADS).map((t) => t.id)).toEqual(["t3", "t2"]);
});

test("na web (PWA) também lê checks, threads e o log pelo hub", async () => {
  const { api, user } = setup({ web: true });
  const checks = await screen.findByRole("group", { name: "Checks do PR #40" });
  await user.click(within(checks).getByRole("button", { name: "Ver log" }));
  expect(await screen.findByText(/erro: falhou o teste/)).toBeInTheDocument();
  expect(api.hubCallsTo("hub.workitem.pr_feedback")).toHaveLength(1);
  expect(screen.getByRole("group", { name: "Threads não resolvidas do PR #40" })).toBeInTheDocument();
});

test("hub anterior ao 1.30: pede a atualização, sem chamar", async () => {
  const { api } = setup({ protocol: "1.29" });
  expect(await screen.findByText(/Atualize o hub \(protocolo 1\.29/)).toBeInTheDocument();
  expect(api.hubCallsTo("hub.workitem.pr_feedback")).toHaveLength(0);
});

test("sem PR aberto: avisa em uma linha", async () => {
  setup({ feedback: { prs: [], checks: [] } });
  expect(await screen.findByText("Sem PR aberto no espelho do hub.")).toBeInTheDocument();
});
