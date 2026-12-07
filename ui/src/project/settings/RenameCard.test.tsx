import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "../../App";
import { FakeDaemonApi } from "../../api/fake";
import {
  HUB_DASHBOARD,
  NO_HEALTH,
  NO_PROPOSALS,
  dashboard,
  hubInfo,
  hubProject,
  hubProjectView,
  hubStatus,
} from "../../test/fixtures";
import { parseRepo } from "./RenameCard";

const MOVED = { owner: "acme", repo: "app", new_owner: "acme-org", new_repo: "acme-web" };

function setup(protocol: string, screenName: "project" | "hub" = "project") {
  let project = hubProject({ gh_owner: "acme", gh_repo: "app", name: "App" });
  const api = new FakeDaemonApi([FakeDaemonApi.wslEnv()])
    .on("dashboard.get", dashboard({ projects: [] }))
    .withHub("ws://hub.example.com:7879/ws", true)
    .onHub("hub.info", hubInfo({ protocol }))
    .onHub(
      "hub.status",
      hubStatus({ warnings: [{ kind: "repo_moved", message: "acme/app agora é acme-org/acme-web" }], moved: [MOVED] }),
    )
    .onHub("hub.projects.list", () => [hubProjectView(project)])
    .onHub("hub.envs.list", [])
    .onHub("hub.dashboard.get", HUB_DASHBOARD)
    .onHub("hub.proposals.list", NO_PROPOSALS)
    .onHub("hub.health.get", NO_HEALTH)
    .onHub("hub.projects.rename", () => {
      project = { ...project, gh_owner: "acme-org", gh_repo: "acme-web" };
      return { project, rev: 9, previous: "acme/app", reapplied: 0, docs_note: null };
    });
  render(
    <App
      api={api}
      initial={
        screenName === "hub"
          ? { name: "hub" }
          : { name: "project", owner: "acme", repo: "app", view: "settings", section: "general" }
      }
    />,
  );
  return { api, user: userEvent.setup() };
}

test("troca com o nome que o hub viu no GitHub e volta ao índice com a mensagem", async () => {
  const { api, user } = setup("1.35");
  const card = await screen.findByRole("region", { name: "Trocar repositório" });
  expect(await within(card).findByText("acme-org/acme-web")).toBeInTheDocument();
  await user.click(within(card).getByRole("button", { name: "Trocar repositório…" }));
  expect(within(card).getByLabelText("Repositório novo")).toHaveValue("acme-org/acme-web");
  await user.click(within(card).getByRole("button", { name: "Trocar repositório" }));
  expect(await screen.findByText(/acme\/app agora é acme-org\/acme-web; os ambientes/)).toBeInTheDocument();
  expect(api.hubCallsTo("hub.projects.rename")[0].params).toEqual(MOVED);
});

test("hub anterior não mostra a troca", async () => {
  setup("1.34");
  await screen.findByRole("region", { name: "Trabalho em andamento" });
  expect(screen.queryByRole("region", { name: "Trocar repositório" })).toBeNull();
});

test("o aviso do hub leva à troca", async () => {
  const { user } = setup("1.35", "hub");
  await user.click(await screen.findByRole("button", { name: "Trocar repositório" }));
  expect(await screen.findByRole("region", { name: "Trocar repositório" })).toBeInTheDocument();
});

test("aceita owner/repo e a URL do GitHub", () => {
  const want = { owner: "acme", repo: "acme.web" };
  for (const t of ["acme/acme.web", " https://github.com/acme/acme.web.git ", "git@github.com:acme/acme.web.git"]) {
    expect(parseRepo(t)).toEqual(want);
  }
  for (const t of ["", "acme", "https://gitlab.com/acme/web", "a/b/c"]) expect(parseRepo(t)).toBeNull();
});
