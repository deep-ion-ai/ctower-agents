// Referências de work item e de mudança (PR/MR) neutras de provedor (spec do
// Jira e GitLab §3.3 e §11, issue #352). Espelho de `ct_core::tracker`
// (`item_ref`, `item_short`, `item_key`, `item_url`, `change_label`,
// `change_short`, `change_ref`, `change_url`): mesmo texto nos dois lados.
//
// O projeto é opcional em tudo: sem ele (tela que não achou o projeto, hub
// anterior à #347) vale o GitHub, como antes da #352.
import type { ForgeConfig, ProjectEndpoints, TrackerConfig } from "../protocol/gen";

// Rótulo de um work item. O #0 é o das sessões do projeto (sem issue).
export const PROJECT_ITEM = 0;
/** Work item da sessão de release do projeto (#204), sem issue. */
export const RELEASE_ITEM = -1;

/**
 * O que as referências precisam do projeto: `owner`/`repo` da forja (no
 * GitLab, `owner` é o caminho sem o último segmento), rastreador e forja.
 * `Project` (ambiente) e `HubProject` (hub) servem os dois. A URL do Jira e
 * o host do GitLab são das conexões: o cadastro só as referencia, e quem
 * responde manda os endereços derivados em `endpoints` (#277; o ambiente em
 * `projects.list` e `dashboard.get`, o hub em `hub.projects.list`,
 * `hub.tree.get` e `hub.dashboard.get`).
 */
export interface ProviderProject {
  gh_owner: string;
  gh_repo: string;
  /** Ausente em hub/ambiente anterior à #347: GitHub. */
  tracker?: TrackerConfig;
  forge?: ForgeConfig;
  /** Endereços e prefixos das conexões (#277); ausente fora das respostas que os derivam. */
  endpoints?: ProjectEndpoints | null;
}

type MaybeProject = ProviderProject | null | undefined;
type Jira = Extract<TrackerConfig, { kind: "jira" }>;
type GitlabTracker = Extract<TrackerConfig, { kind: "gitlab" }>;
type Gitlab = Extract<ForgeConfig, { kind: "gitlab" }>;

function jiraOf(p: MaybeProject): Jira | null {
  return p?.tracker?.kind === "jira" ? (p.tracker as Jira) : null;
}

function gitlabTrackerOf(p: MaybeProject): GitlabTracker | null {
  return p?.tracker?.kind === "gitlab" ? (p.tracker as GitlabTracker) : null;
}

function gitlabOf(p: MaybeProject): Gitlab | null {
  return p?.forge?.kind === "gitlab" ? (p.forge as Gitlab) : null;
}

/** O projeto tem as issues no Jira. */
export const isJiraProject = (p: MaybeProject) => jiraOf(p) !== null;
/** O projeto tem as issues no GitLab (épico #460). */
export const isGitlabTrackerProject = (p: MaybeProject) => gitlabTrackerOf(p) !== null;
/** As issues vêm do ambiente de sync (Jira ou GitLab, #466), não do hub. */
export const isEnvSyncedProject = (p: MaybeProject) => isJiraProject(p) || isGitlabTrackerProject(p);
/** O projeto tem o repositório no GitLab. */
export const isGitlabProject = (p: MaybeProject) => gitlabOf(p) !== null;

const jiraKey = (j: Jira, n: number) => `${j.project_key}-${n}`;

/** URL da conexão do Jira do projeto, sem barra final (`endpoints`, #277). */
const jiraUrl = (p: MaybeProject) => (p?.endpoints?.jira_url ?? "").replace(/\/+$/, "");

/** Host da conexão do GitLab do projeto (`endpoints`, #277). */
const gitlabHost = (p: MaybeProject) => p?.endpoints?.gitlab_host ?? "";

/**
 * Caminho do projeto das issues do GitLab (`grupo/projeto/app`): o do
 * rastreador ou, vazio, o `owner/repo` do projeto (`GitlabTrackerConfig::path`).
 */
function trackerPath(p: ProviderProject, g: GitlabTracker): string {
  const path = g.path.replace(/^\/+|\/+$/g, "");
  return path || `${p.gh_owner}/${p.gh_repo}`;
}

/** Caminho do projeto das issues do GitLab (`grupo/projeto/app`); `null` fora do rastreador GitLab. */
export function gitlabTrackerPath(p: MaybeProject): string | null {
  const g = gitlabTrackerOf(p);
  return p && g ? trackerPath(p, g) : null;
}

/**
 * Referência completa: `owner/repo#12` no GitHub, `grupo/projeto#12` no
 * GitLab, `PROJ-5450` no Jira (`item_ref`).
 */
export function itemFullRef(p: MaybeProject, n: number): string {
  const j = jiraOf(p);
  if (j) return jiraKey(j, n);
  const g = gitlabTrackerOf(p);
  if (p && g) return `${trackerPath(p, g)}#${n}`;
  return p ? `${p.gh_owner}/${p.gh_repo}#${n}` : `#${n}`;
}

/** Referência curta, dentro do projeto: `#12` ou `PROJ-5450` (`item_short`). */
export function itemShort(p: MaybeProject, n: number): string {
  const j = jiraOf(p);
  return j ? jiraKey(j, n) : `#${n}`;
}

/** O `{key}` do padrão de branch: `12` ou `PROJ-5450` (`item_key`). */
export function itemKey(p: MaybeProject, n: number): string {
  const j = jiraOf(p);
  return j ? jiraKey(j, n) : String(n);
}

/**
 * Link da issue: `https://github.com/owner/repo/issues/12`,
 * `<jira>/browse/PROJ-5450` ou `https://<host>/grupo/projeto/-/issues/12`
 * (`item_url`).
 */
export function itemUrl(p: ProviderProject, n: number): string {
  const j = jiraOf(p);
  if (j) return `${jiraUrl(p)}/browse/${jiraKey(j, n)}`;
  const g = gitlabTrackerOf(p);
  if (g) return `https://${gitlabHost(p)}/${trackerPath(p, g)}/-/issues/${n}`;
  return `https://github.com/${p.gh_owner}/${p.gh_repo}/issues/${n}`;
}

/** Nome do rastreador nas telas: `GitHub`, `Jira` ou `GitLab`. */
export const trackerLabel = (p: MaybeProject) => (jiraOf(p) ? "Jira" : gitlabTrackerOf(p) ? "GitLab" : "GitHub");

/**
 * Rastreadores de um conjunto de projetos, para o que vale para todos (o
 * sync): `GitHub`, `Jira`, `GitHub e Jira`, `GitHub, Jira e GitLab`…; sem
 * projeto, `GitHub`.
 */
export function trackersText(projects: readonly MaybeProject[]): string {
  const kinds = new Set(projects.filter(Boolean).map(trackerLabel));
  const list = (["GitHub", "Jira", "GitLab"] as const).filter((k) => kinds.has(k));
  if (list.length === 0) return "GitHub";
  return list.length <= 2 ? list.join(" e ") : `${list.slice(0, -1).join(", ")} e ${list[list.length - 1]}`;
}

/** Nome da forja nas telas: `GitHub` ou `GitLab` (`ForgeKind::label`). */
export const forgeLabel = (p: MaybeProject) => (gitlabOf(p) ? "GitLab" : "GitHub");

/** Nome da mudança na forja: `PR` ou `MR` (`change_label`). */
export const changeLabel = (p: MaybeProject) => (gitlabOf(p) ? "MR" : "PR");

/**
 * Nome da mudança de um conjunto de projetos (grupos que misturam
 * projetos): `PR`, `MR` ou `PR/MR`; sem projeto, `PR`.
 */
export function changeLabels(projects: readonly MaybeProject[]): string {
  const labels = new Set(projects.map(changeLabel));
  const list = (["PR", "MR"] as const).filter((k) => labels.has(k));
  return list.length ? list.join("/") : "PR";
}

/** Referência curta da mudança: `#30` ou `!30`, o `iid` (`change_short`). */
export const changeShort = (p: MaybeProject, n: number) => (gitlabOf(p) ? `!${n}` : `#${n}`);

/** `PR #30` ou `MR !30` (`change_ref`). */
export const changeRef = (p: MaybeProject, n: number) => `${changeLabel(p)} ${changeShort(p, n)}`;

/** Caminho do projeto no GitLab; o do cadastro ou `owner/repo`. */
function gitlabPath(p: ProviderProject, g: Gitlab): string {
  const path = g.path.replace(/^\/+|\/+$/g, "");
  return path || `${p.gh_owner}/${p.gh_repo}`;
}

/**
 * Link da mudança quando a forja não deu um (o espelho guarda o `html_url`
 * do PR ou o `web_url` do MR): `https://github.com/<owner>/<repo>/pull/<n>`
 * ou `https://<host>/<path>/-/merge_requests/<iid>` (`change_url`).
 */
export function changeUrl(p: ProviderProject, n: number): string {
  const g = gitlabOf(p);
  if (g) return `https://${gitlabHost(p)}/${gitlabPath(p, g)}/-/merge_requests/${n}`;
  return `https://github.com/${p.gh_owner}/${p.gh_repo}/pull/${n}`;
}

/**
 * Link de criação da mudança da branch para a base: o compare do GitHub, ou
 * o `merge_requests/new` do GitLab (spec §11).
 */
export function changeNewUrl(p: ProviderProject, branch: string, base: string): string {
  const g = gitlabOf(p);
  if (g) {
    const q = `merge_request[source_branch]=${encodeURIComponent(branch)}&merge_request[target_branch]=${encodeURIComponent(base)}`;
    return `https://${gitlabHost(p)}/${gitlabPath(p, g)}/-/merge_requests/new?${q}`;
  }
  return `https://github.com/${p.gh_owner}/${p.gh_repo}/compare/${base}...${encodeURIComponent(branch)}?expand=1`;
}

/** Página do repositório na forja: `https://github.com/owner/repo` ou `https://<host>/<path>`. */
export function repoUrl(p: ProviderProject): string {
  const g = gitlabOf(p);
  return g ? `https://${gitlabHost(p)}/${gitlabPath(p, g)}` : `https://github.com/${p.gh_owner}/${p.gh_repo}`;
}

/** Página do projeto no Jira (`<jira>/browse/PROJ`); `null` fora do Jira. */
export function jiraProjectUrl(p: MaybeProject): string | null {
  const j = jiraOf(p);
  return j ? `${jiraUrl(p)}/browse/${j.project_key}` : null;
}

/** Work item sem issue: a sessão do projeto (#0) ou a de release (#-1, #204). Roda no clone principal. */
export const noIssue = (n: number | null | undefined): boolean => n !== null && n !== undefined && n <= PROJECT_ITEM;

/** "planejamento" ou "release": o item sem issue nos rótulos curtos. */
export const noIssueLabel = (n: number): string => (n === RELEASE_ITEM ? "release" : "planejamento");

/** "#31", "PROJ-31", "sessão do projeto" ou "sessão de release". */
export function itemRef(n: number, p?: MaybeProject): string {
  if (n === RELEASE_ITEM) return "sessão de release";
  return n === PROJECT_ITEM ? "sessão do projeto" : itemShort(p, n);
}

/** "#31 Título", "PROJ-31 Título", "Sessão do projeto" ou "Sessão de release". */
export function itemTitle(wi: { gh_number: number; title?: string | null }, p?: MaybeProject): string {
  if (wi.gh_number === RELEASE_ITEM) return "Sessão de release";
  return wi.gh_number === PROJECT_ITEM ? "Sessão do projeto" : `${itemShort(p, wi.gh_number)} ${wi.title ?? ""}`.trim();
}

/**
 * Número de uma referência digitada na busca: `43`, `#43`, no Jira
 * `PROJ-43` e no GitLab `grupo/projeto#43` (o prefixo de outro projeto não
 * casa). `null` se não é número.
 */
export function numberQuery(q: string, p?: MaybeProject): string | null {
  let s = q.trim().toLowerCase();
  const g = gitlabTrackerOf(p);
  if (g && p) {
    const prefix = `${trackerPath(p, g).toLowerCase()}#`;
    if (s.startsWith(prefix)) s = s.slice(prefix.length);
  }
  s = s.replace(/^#/, "");
  const j = jiraOf(p);
  if (j) {
    const prefix = `${j.project_key.toLowerCase()}-`;
    if (s.startsWith(prefix)) s = s.slice(prefix.length);
  }
  return /^\d+$/.test(s) ? s : null;
}
