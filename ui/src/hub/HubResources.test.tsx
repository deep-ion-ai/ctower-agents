import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "../App";
import { ApiError, RPC_CODES } from "../api/errors";
import { FakeDaemonApi } from "../api/fake";
import { HUB_DASHBOARD, NO_HEALTH, NO_PROPOSALS, dashboard, hubInfo, hubMachine, hubStatus } from "../test/fixtures";
import { webApi } from "../test/web";

function desktopApi() {
  return new FakeDaemonApi([FakeDaemonApi.wslEnv()])
    .on("dashboard.get", dashboard({ projects: [] }))
    .on("sync.now", [])
    .withHub()
    .onHub("hub.info", hubInfo())
    .onHub("hub.status", hubStatus())
    .onHub("hub.projects.list", [])
    .onHub("hub.envs.list", [])
    .onHub("hub.dashboard.get", HUB_DASHBOARD)
    .onHub("hub.proposals.list", NO_PROPOSALS)
    .onHub("hub.health.get", NO_HEALTH);
}

const section = () => screen.findByRole("region", { name: "Recursos" });

test("Hub › Recursos: sistema, CPU, memória com o tom e os discos com o papel dados", async () => {
  const api = desktopApi().onHub("hub.resources.get", hubMachine());
  render(<App api={api} initial={{ name: "hub", section: "resources" }} />);
  const r = await section();
  expect(await within(r).findByText("acme-hub")).toBeInTheDocument();
  expect(within(r).getByRole("meter", { name: "Memória usada" }).getAttribute("aria-valuetext")).toMatch(/· aviso$/);
  const srv = within(r).getByRole("meter", { name: "/srv" });
  expect(srv).toBeInTheDocument();
  expect(within(r).getAllByText("dados").length).toBeGreaterThan(0);
  expect(within(r).queryByText(/Máquina virtual do WSL/)).not.toBeInTheDocument();
  // Na trilha e no painel lateral, no grupo Operação.
  expect(screen.getByRole("navigation", { name: "Trilha" })).toHaveTextContent("HubOperaçãoRecursos");
});

test("Hub › Recursos: relê a cada 5 s com a janela visível e para fora de vista", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  let visibility: DocumentVisibilityState = "visible";
  const spy = vi.spyOn(document, "visibilityState", "get").mockImplementation(() => visibility);
  try {
    const api = desktopApi().onHub("hub.resources.get", hubMachine());
    render(<App api={api} initial={{ name: "hub", section: "resources" }} />);
    await section();
    await waitFor(() => expect(api.hubCallsTo("hub.resources.get").length).toBeGreaterThanOrEqual(1));
    const first = api.hubCallsTo("hub.resources.get").length;
    await act(() => vi.advanceTimersByTimeAsync(5_000));
    expect(api.hubCallsTo("hub.resources.get").length).toBe(first + 1);
    visibility = "hidden";
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(api.hubCallsTo("hub.resources.get").length).toBe(first + 1);
  } finally {
    spy.mockRestore();
    vi.useRealTimers();
  }
});

test("Hub › Recursos: hub antigo pede a atualização e leva a Manutenção › Atualizações › Hub", async () => {
  const api = desktopApi().onHub("hub.resources.get", () => {
    throw new ApiError("método desconhecido: hub.resources.get", RPC_CODES.METHOD_NOT_FOUND);
  });
  render(<App api={api} initial={{ name: "hub", section: "resources" }} />);
  const r = await section();
  expect(await within(r).findByText(/atualize o hub para ver os recursos/)).toBeInTheDocument();
  await userEvent.setup().click(within(r).getByRole("button", { name: /Atualizações › Hub/ }));
  expect(screen.getByRole("tab", { name: "Manutenção · Atualizações · Hub" })).toHaveAttribute("aria-selected", "true");
});

test("web: Hub › Recursos aparece e lê o hub.resources.get", async () => {
  const api = webApi().onHub("hub.resources.get", hubMachine());
  render(<App api={api} initial={{ name: "hub", section: "resources" }} />);
  const r = await section();
  expect(await within(r).findByRole("meter", { name: "/srv" })).toBeInTheDocument();
  expect(within(r).queryByText(/fica só no app desktop/)).not.toBeInTheDocument();
});

test("web: hub antigo pede a atualização sem o atalho do desktop", async () => {
  const api = webApi().onHub("hub.resources.get", () => {
    throw new ApiError("método desconhecido", RPC_CODES.METHOD_NOT_FOUND);
  });
  render(<App api={api} initial={{ name: "hub", section: "resources" }} />);
  const r = await section();
  expect(await within(r).findByText("A atualização fica no app desktop.")).toBeInTheDocument();
  expect(within(r).queryByRole("button")).not.toBeInTheDocument();
});
