import type { HubTrackerStatus, TrackerReadiness } from "../protocol/hub-gen";
import { gitlabHubProject, jiraHubProject } from "../test/fixtures";
import {
  DEFAULT_TYPE_MAP,
  EMPTY_GITLAB_TRACKER,
  EMPTY_JIRA,
  branchPreview,
  connectionId,
  githubConnOf,
  githubParams,
  hostsOf,
  hubSupportsGitlabTracker,
  hubSupportsJira,
  extraFieldErrors,
  extraFieldsChanged,
  extraFieldsParam,
  gitlabParams,
  gitlabTrackerFormOf,
  jiraFieldCatalog,
  jiraFormOf,
  kindOf,
  parseLabelMap,
  parseLabels,
  parseTypeMap,
  providerParams,
  readinessChecks,
  searchJiraFields,
  sessionReadiness,
  syncedByEnv,
  typedFieldId,
} from "./tracker";

/** Formulário com as duas conexões escolhidas (#238): sem elas, o cadastro não vai ao hub. */
const CONNECTED = { ...EMPTY_JIRA, jira_conn: "7", gitlab_conn: "8" };

test("conexão do projeto: o id do seletor, ou nenhum", () => {
  expect(connectionId("7")).toBe(7);
  expect(connectionId(" 12 ")).toBe(12);
  expect(connectionId("")).toBeNull();
  expect(connectionId("0")).toBeNull();
  expect(connectionId("jira-empresa")).toBeNull();
});

test("cadastro sem conexão não vai ao hub: a URL e a credencial vêm da conexão", () => {
  expect(providerParams(EMPTY_JIRA)).toEqual({ error: "escolha a conexão do Jira (Hub › Conexões)" });
  expect(providerParams({ ...EMPTY_JIRA, jira_conn: "7" })).toEqual({
    error: "escolha a conexão do GitLab (Hub › Conexões)",
  });
  const params = providerParams(CONNECTED);
  expect(params).toMatchObject({
    tracker: { kind: "jira", connection: 7 },
    forge: { kind: "gitlab", connection: 8 },
  });
  // O projeto só referencia a conexão (#277): sem URL, host nem comando.
  const { tracker, forge } = params as { tracker: Record<string, unknown>; forge: Record<string, unknown> };
  for (const k of ["url", "credential_cmd", "config_file"]) expect(tracker).not.toHaveProperty(k);
  for (const k of ["host", "credential_cmd"]) expect(forge).not.toHaveProperty(k);
});

test("prévia do padrão de branch como o daemon gera", () => {
  expect(branchPreview("{prefix}/{key}-{slug}", "PROJ")).toBe("feat/PROJ-5450-portar-o-plugin");
  expect(branchPreview("{key}", "PROJ")).toBe("PROJ-5450");
  expect(branchPreview("{prefix}/{n}-{slug}", null)).toBe("feat/5450-portar-o-plugin");
  expect(branchPreview("{prefix}/{slug}", "X")).toBeNull();
  expect(branchPreview("{x}-{n}", "X")).toBeNull();
});

test("mapa de tipos: Tipo=papel, com os papéis conhecidos", () => {
  expect(parseTypeMap(DEFAULT_TYPE_MAP)).toEqual({ map: { Epic: "epic", Épico: "epic", Bug: "bug", Erro: "bug" } });
  expect(parseTypeMap("Sub-tarefa=ignore, ")).toEqual({ map: { "Sub-tarefa": "ignore" } });
  expect(parseTypeMap("Tarefa")).toHaveProperty("error");
  expect(parseTypeMap("=epic")).toHaveProperty("error");
});

test("formulário do cadastro ida e volta", () => {
  // Cadastro anterior ao modo sprint ativa e sem JQL: o formulário pede o JQL.
  const legado = jiraFormOf(jiraHubProject());
  expect(legado).toMatchObject({ active_sprint_only: false, jql: "", max_issues: "100" });
  expect(providerParams(legado)).toHaveProperty("error");
  const f = { ...legado, jql: "labels = web", jira_conn: "7", gitlab_conn: "8" };
  expect(f).toMatchObject({ jira_key: "PROJ", branch_pattern: "{key}", attribution: false, type_map: "Epic=epic, Bug=bug" });
  const pv = providerParams(f);
  expect(pv).toMatchObject({
    tracker: { kind: "jira", project_key: "PROJ", epic_link_field: "customfield_10601", jql: "labels = web", max_issues: 100, connection: 7 },
    forge: { kind: "gitlab", clone_url: "https://gitlab.example.com/grupo/projeto/app.git", connection: 8 },
  });
  expect(providerParams({ ...CONNECTED, type_map: "x" })).toHaveProperty("error");
  // Projeto novo: sprint ativa, sem JQL.
  expect(providerParams(CONNECTED)).toMatchObject({ tracker: { active_sprint_only: true, jql: "", max_issues: 100 } });
  expect(providerParams({ ...CONNECTED, active_sprint_only: false, jql: "x", max_issues: "5001" })).toHaveProperty("error");
});

test("kindOf: só GitHub + GitHub e GitLab + Jira são tipos de projeto", () => {
  expect(kindOf("github", "github")).toBe("github");
  expect(kindOf("gitlab", "jira")).toBe("jira");
  expect(kindOf("github", "jira")).toBeNull();
  expect(kindOf("gitlab", "github")).toBeNull();
  expect(hostsOf("jira")).toEqual({ code: "gitlab", issues: "jira" });
  expect(hostsOf("github")).toEqual({ code: "github", issues: "github" });
});

test("hubSupportsJira: protocolo 1.5 ou maior; sem hub.info não bloqueia", () => {
  expect(hubSupportsJira("1.5")).toBe(true);
  expect(hubSupportsJira("1.4")).toBe(false);
  expect(hubSupportsJira("1.3")).toBe(false);
  expect(hubSupportsJira("1.10")).toBe(true);
  expect(hubSupportsJira("2.0")).toBe(true);
  expect(hubSupportsJira("1.2")).toBe(false);
  expect(hubSupportsJira("1.0")).toBe(false);
  expect(hubSupportsJira("0.9")).toBe(false);
  expect(hubSupportsJira(null)).toBe(true);
  expect(hubSupportsJira(undefined)).toBe(true);
});

test("catálogo de campos do Jira vem do tracker_status, ou vazio", () => {
  const field = { id: "customfield_10099", name: "Responsável pela implementação", datatype: "user" };
  const status = (custom_fields: unknown) =>
    ({
      env_id: "e",
      env_name: "e",
      received_at: 1,
      readiness: { jira: { custom_fields } },
    }) as unknown as HubTrackerStatus;
  expect(jiraFieldCatalog({ tracker_status: status([field]) })).toEqual([field]);
  expect(jiraFieldCatalog({ tracker_status: null })).toEqual([]);
  // Hub anterior: o status chega sem a chave.
  expect(jiraFieldCatalog({ tracker_status: status(undefined) })).toEqual([]);
});

const CATALOG = [
  { id: "customfield_10099", name: "Responsável pela implementação", datatype: "user" },
  { id: "customfield_10098", name: "Responsável pela revisão", datatype: "user" },
  { id: "customfield_10097", name: "Sistema", datatype: "option" },
];

test("busca no catálogo por nome ou ID, sem maiúsculas nem acentos, com teto", () => {
  const ids = (q: string) => searchJiraFields(CATALOG, q).options.map((f) => f.id);
  expect(ids("responsavel")).toEqual(["customfield_10099", "customfield_10098"]);
  expect(ids("IMPLEMENTAÇÃO")).toEqual(["customfield_10099"]);
  expect(ids("10097")).toEqual(["customfield_10097"]);
  expect(ids("")).toHaveLength(3);
  expect(searchJiraFields(CATALOG, "respons", 1)).toEqual({ options: [CATALOG[0]], more: 1 });
});

test("ID digitado na combobox sem escolher a opção", () => {
  // Sem catálogo: o texto é o ID.
  expect(typedFieldId([], " customfield_1 ")).toBe("customfield_1");
  // Com catálogo: ID exato, nome exato (sem acento), ou customfield_ fora dele.
  expect(typedFieldId(CATALOG, "CUSTOMFIELD_10099")).toBe("customfield_10099");
  expect(typedFieldId(CATALOG, "sistema")).toBe("customfield_10097");
  expect(typedFieldId(CATALOG, "customfield_999")).toBe("customfield_999");
  expect(typedFieldId(CATALOG, "Respons")).toBe("");
  expect(typedFieldId(CATALOG, "  ")).toBe("");
});

test("campos do projeto: ida e volta no formulário e validação como no hub", () => {
  // Cadastro anterior, sem a lista.
  expect(jiraFormOf(jiraHubProject()).extra_fields).toEqual([]);
  const p = jiraHubProject();
  if (p.tracker?.kind === "jira") {
    Object.assign(p.tracker, { extra_fields: [{ id: "customfield_10099", label: "Implementação" }] });
  }
  const f = { ...jiraFormOf(p), jql: "x", jira_conn: "7", gitlab_conn: "8" };
  expect(f.extra_fields).toEqual([{ id: "customfield_10099", label: "Implementação" }]);
  const extra = [
    { id: " customfield_10099 ", label: " Implementação " },
    { id: "customfield_10097", label: "Sistema" },
  ];
  expect(providerParams({ ...f, extra_fields: extra })).toMatchObject({
    tracker: {
      extra_fields: [
        { id: "customfield_10099", label: "Implementação" },
        { id: "customfield_10097", label: "Sistema" },
      ],
    },
  });
  const err = (rows: { id: string; label: string }[]) => {
    const r = extraFieldsParam(rows);
    return "error" in r ? r.error : null;
  };
  expect(err([{ id: "", label: "" }])).toMatch(/informe o campo do Jira na linha 1/);
  expect(err([{ id: "customfield_1", label: " " }])).toMatch(/informe o rótulo na tela do campo customfield_1/);
  expect(err([extra[0], { id: "CUSTOMFIELD_10099", label: "B" }])).toMatch(
    /o campo CUSTOMFIELD_10099 aparece mais de uma vez \(linha 2\)/,
  );
  const many = Array.from({ length: 21 }, (_, i) => ({ id: `customfield_${i}`, label: "X" }));
  expect(err(many)).toMatch(/no máximo 20 campos/);
  expect(err(many.slice(0, 20))).toBeNull();
  expect(providerParams({ ...f, extra_fields: many })).toHaveProperty("error");
  // Erros por linha, para mostrar junto dela.
  expect(
    extraFieldErrors([
      { id: "customfield_1", label: "A" },
      { id: "customfield_1", label: "B" },
      { id: "customfield_2", label: "" },
      { id: "", label: "D" },
      { id: "", label: "" },
    ]),
  ).toEqual([
    null,
    "Campo repetido: customfield_1 já está na linha 1.",
    "Informe o rótulo na tela.",
    "Escolha um campo da lista ou digite o ID (customfield_…).",
    null,
  ]);
  // Mudança na lista (espaços à parte) entra na edição.
  expect(extraFieldsChanged([{ id: "a ", label: "b" }], [{ id: "a", label: " b" }])).toBe(false);
  expect(extraFieldsChanged([{ id: "a", label: "b" }], [{ id: "a", label: "c" }])).toBe(true);
  expect(extraFieldsChanged([], [{ id: "a", label: "b" }])).toBe(true);
});

test("prontidão: credencial vinda do cache aparece como tal (#268)", () => {
  const r = (cached: boolean): TrackerReadiness => ({
    owner: "acme",
    repo: "acme-web",
    checked_at: 1,
    jira: {
      cli: "1.7.0",
      config_present: true,
      server_matches: true,
      credential_ok: true,
      credential_cached: cached,
      me_ok: true,
      server_version: "8.5.2",
      error: null,
      custom_fields: [],
    },
    gitlab: { cli: "1.124.0", credential_ok: true, credential_cached: cached, api_ok: true, error: null },
  });
  const cred = (c: ReturnType<typeof readinessChecks>) => [
    c.jira.find((i) => i.label === "credencial do Jira ok"),
    c.gitlab.find((i) => i.label === "credencial do GitLab ok"),
  ];
  for (const item of cred(readinessChecks(r(true)))) {
    expect(item?.ok).toBe(true);
    expect(item?.value).toBe('token em cache; "Buscar issues agora" resolve de novo');
  }
  for (const item of cred(readinessChecks(r(false)))) expect(item?.value).toBeUndefined();
});

test("conexão GitHub do projeto e parâmetros (#275)", () => {
  expect(githubConnOf({ tracker: { kind: "github" }, forge: { kind: "github" } })).toBeNull();
  expect(githubConnOf({ tracker: { kind: "github" }, forge: { kind: "github", connection: 4 } })).toBe(4);
  expect(githubConnOf({ tracker: { kind: "github", connection: 3 }, forge: { kind: "github", connection: 4 } })).toBe(3);
  expect(githubParams("3")).toEqual({
    tracker: { kind: "github", connection: 3 },
    forge: { kind: "github", connection: 3 },
  });
  expect(githubParams("")).toEqual({
    tracker: { kind: "github", connection: null },
    forge: { kind: "github", connection: null },
  });
});

// Rastreador GitLab (épico #460).
test("hubSupportsGitlabTracker: protocolo 1.39 ou maior; sem hub.info não bloqueia", () => {
  expect(hubSupportsGitlabTracker("1.38")).toBe(false);
  expect(hubSupportsGitlabTracker("1.39")).toBe(true);
  expect(hubSupportsGitlabTracker("2.0")).toBe(true);
  expect(hubSupportsGitlabTracker(null)).toBe(true);
});

test("tipo do projeto: GitLab + GitLab é aceito; as outras combinações com GitLab, não", () => {
  expect(kindOf("gitlab", "gitlab")).toBe("gitlab");
  expect(kindOf("github", "gitlab")).toBeNull();
  expect(hostsOf("gitlab")).toEqual({ code: "gitlab", issues: "gitlab" });
  expect(kindOf(hostsOf("gitlab").code, hostsOf("gitlab").issues)).toBe("gitlab");
});

test("mapa de labels: label=papel, só bug, chore e ignore", () => {
  expect(parseLabelMap("bug=bug, Manutenção = chore , x=IGNORE")).toEqual({
    map: { bug: "bug", Manutenção: "chore", x: "ignore" },
  });
  expect(parseLabelMap("")).toEqual({ map: {} });
  expect(parseLabelMap("bug=epic")).toEqual({ error: expect.stringContaining('"bug=epic"') });
  expect(parseLabelMap("bug")).toHaveProperty("error");
  expect(parseLabelMap("=bug")).toHaveProperty("error");
});

test("labels do filtro: sem vazias nem repetidas", () => {
  expect(parseLabels(" a, ,b,A, c ")).toEqual(["a", "b", "c"]);
  expect(parseLabels("")).toEqual([]);
});

test("gitlabParams: conexão e URL obrigatórias, rastreador com a conexão da forja", () => {
  const form = { ...EMPTY_GITLAB_TRACKER, path: "/grupo/projeto/", labels: "time-a", milestone: " v1 " };
  expect(gitlabParams(form, "", "8")).toHaveProperty("error");
  expect(gitlabParams(form, "https://gitlab.example.com/grupo/projeto.git", "")).toEqual({
    error: expect.stringContaining("conexão do GitLab"),
  });
  expect(gitlabParams(form, " https://gitlab.example.com/grupo/projeto.git ", "8")).toEqual({
    tracker: {
      kind: "gitlab",
      path: "grupo/projeto",
      epic_label: "epic",
      label_map: { bug: "bug" },
      labels: ["time-a"],
      milestone: "v1",
      max_issues: 100,
      connection: 8,
    },
    forge: { kind: "gitlab", clone_url: "https://gitlab.example.com/grupo/projeto.git", connection: 8 },
  });
  expect(gitlabParams({ ...form, epic_label: "  " }, "u", "8")).toMatchObject({ tracker: { epic_label: "epic" } });
  expect(gitlabParams({ ...form, max_issues: "0" }, "u", "8")).toEqual({
    error: expect.stringContaining("de 1 a 5000"),
  });
  expect(gitlabParams({ ...form, max_issues: "5001" }, "u", "8")).toHaveProperty("error");
  expect(gitlabParams({ ...form, label_map: "x=epic" }, "u", "8")).toHaveProperty("error");
});

test("formulário do rastreador GitLab preenchido com o cadastro", () => {
  const p = gitlabHubProject({
    tracker: {
      kind: "gitlab",
      path: "grupo/projeto/app",
      epic_label: "épico",
      label_map: { bug: "bug", tarefa: "chore" },
      labels: ["a", "b"],
      milestone: "v1",
      max_issues: 40,
      connection: 8,
    },
  });
  expect(gitlabTrackerFormOf(p)).toEqual({
    path: "grupo/projeto/app",
    epic_label: "épico",
    label_map: "bug=bug, tarefa=chore",
    labels: "a, b",
    milestone: "v1",
    max_issues: "40",
  });
  expect(gitlabTrackerFormOf(jiraHubProject())).toEqual(EMPTY_GITLAB_TRACKER);
  // O formulário da forja (URL e conexão) vem do `jiraFormOf`.
  expect(jiraFormOf(p)).toMatchObject({ gitlab_url: "https://gitlab.example.com/grupo/projeto/app.git", gitlab_conn: "8" });
});

test("prontidão do rastreador GitLab: sem o Jira, com o escopo api (#466)", () => {
  const r = (api_scope: boolean | undefined): TrackerReadiness => ({
    owner: "grupo/projeto",
    repo: "app",
    checked_at: 1,
    jira: {
      cli: null,
      config_present: false,
      server_matches: false,
      credential_ok: false,
      me_ok: false,
      server_version: null,
      error: null,
      custom_fields: [],
    },
    gitlab: { cli: "1.124.0", credential_ok: true, api_ok: true, api_scope, error: null },
  });
  const scope = (c: ReturnType<typeof readinessChecks>) => c.gitlab.find((i) => i.label === "token do GitLab com o escopo api");
  const ok = readinessChecks(r(true), "gitlab");
  expect(ok.jira).toEqual([]);
  expect(ok.gitlab.every((c) => c.ok)).toBe(true);
  expect(scope(ok)?.value).toBeUndefined();
  // O GitLab que não diz os escopos não impede.
  expect(scope(readinessChecks(r(undefined), "gitlab"))).toMatchObject({ ok: true, value: "escopos não conferidos" });
  const no = scope(readinessChecks(r(false), "gitlab"));
  expect(no?.ok).toBe(false);
  expect(no?.fix).toMatch(/escopo api/);
  // No Jira + GitLab, o escopo não é conferido.
  expect(scope(readinessChecks(r(false)))).toBeUndefined();

  const p = gitlabHubProject();
  expect(syncedByEnv(p) && syncedByEnv(jiraHubProject())).toBe(true);
  expect(syncedByEnv({ tracker: { kind: "github" } })).toBe(false);
  expect(sessionReadiness(p, [])).toEqual({ unknown: true });
  expect(sessionReadiness(p, [r(true)])).toBeNull();
  const s = sessionReadiness(p, [{ ...r(false), gitlab: { ...r(false).gitlab, error: "sem o escopo api" } }]);
  expect(s).toEqual({ unknown: false, missing: [expect.objectContaining({ label: "token do GitLab com o escopo api" })], errors: ["sem o escopo api"] });
});
