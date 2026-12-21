// Projetos Jira + GitLab no Hub (#348, spec do Jira e GitLab §5, §8.4 e §11):
// formulário, prévia do padrão de branch e o que a prontidão do ambiente de
// sync pede para configurar. Funções puras, testadas em tracker.test.ts.
import type {
  GitlabConfig,
  GitlabLabelRole,
  GitlabTrackerConfig,
  HubProject,
  HubProjectView,
  JiraConfig,
  JiraFieldInfo,
  JiraTypeRole,
  TrackerReadiness,
} from "../protocol/hub-gen";
import { projectRef, providerOf } from "./providers";

/**
 * Tipo do projeto no cadastro: GitHub, issues no Jira e repositório no
 * GitLab, ou issues e repositório no GitLab (épico #460).
 */
export type ProjectKindForm = "github" | "jira" | "gitlab";

/** Repositório do código-fonte, escolhido no cadastro. */
export type CodeHostForm = "github" | "gitlab";
/** Repositório de demandas (issues), escolhido no cadastro. */
export type IssueHostForm = "github" | "jira" | "gitlab";

/** Os dois campos do cadastro a partir do tipo (edição, quarentena do GitLab). */
export const hostsOf = (k: ProjectKindForm): { code: CodeHostForm; issues: IssueHostForm } =>
  k === "jira"
    ? { code: "gitlab", issues: "jira" }
    : k === "gitlab"
      ? { code: "gitlab", issues: "gitlab" }
      : { code: "github", issues: "github" };

/**
 * Tipo do projeto pelos dois campos; `null` = combinação que o hub ainda não
 * aceita (`ProjectProvider::validate`: GitHub + GitHub, GitLab + Jira ou
 * GitLab + GitLab).
 */
export function kindOf(code: CodeHostForm, issues: IssueHostForm): ProjectKindForm | null {
  if (code === "github" && issues === "github") return "github";
  if (code === "gitlab" && issues === "jira") return "jira";
  if (code === "gitlab" && issues === "gitlab") return "gitlab";
  return null;
}

/**
 * Protocolo do hub a partir do qual `hub.projects.add` aceita `tracker` e
 * `forge` (#348): o 1.5, do épico #353 (o 1.3 e o 1.4 da develop são os do
 * épico #205, sem Jira/GitLab).
 */
export const JIRA_PROTOCOL = "1.5";

/**
 * O hub aceita projeto Jira + GitLab? Hub anterior ao protocolo 1.5 ignora
 * `tracker` e `forge` e recusa o cadastro pedindo `url`. Sem `hub.info`
 * (ainda carregando), não bloqueia: o hub confere de novo.
 */
export function hubSupportsJira(protocol: string | null | undefined): boolean {
  return protocolAtLeast(protocol, JIRA_PROTOCOL);
}

/** Protocolo do hub a partir do qual o rastreador pode ser o GitLab (épico #460). */
export const GITLAB_TRACKER_PROTOCOL = "1.39";

/** O hub aceita projeto GitLab + GitLab? Um anterior não conhece o rastreador `gitlab` e recusa o cadastro. */
export function hubSupportsGitlabTracker(protocol: string | null | undefined): boolean {
  return protocolAtLeast(protocol, GITLAB_TRACKER_PROTOCOL);
}

/** `protocol` é `want` ou maior; ausente ou ilegível não bloqueia. */
function protocolAtLeast(protocol: string | null | undefined, want: string): boolean {
  if (!protocol) return true;
  const [major, minor] = protocol.split(".").map((n) => Number.parseInt(n, 10));
  const [wantMajor, wantMinor] = want.split(".").map(Number);
  if (Number.isNaN(major)) return true;
  return major > wantMajor || (major === wantMajor && (Number.isNaN(minor) ? 0 : minor) >= wantMinor);
}

/** Campos do Jira + GitLab no formulário de Hub › Projetos. */
export interface JiraForm {
  /** Conexão do Jira (`hub.connections`, #238): URL e credencial vêm dela. */
  jira_conn: string;
  jira_key: string;
  /** Sync só da sprint ativa (`sprint in openSprints()`), sem JQL nem limite. */
  active_sprint_only: boolean;
  /** JQL do sync; obrigatório sem `active_sprint_only`. */
  jql: string;
  /** Limite de issues sincronizadas (as mais recentes do JQL), sem `active_sprint_only`. */
  max_issues: string;
  /** URL de clone do GitLab (HTTPS ou SSH); host e caminho saem dela. */
  gitlab_url: string;
  /** Conexão do GitLab (#238): host e credencial vêm dela. */
  gitlab_conn: string;
  /** Vazio = o padrão do Jira (`{prefix}/{key}-{slug}`). */
  branch_pattern: string;
  attribution: boolean;
  /** `Tipo=papel`, separados por vírgula. */
  type_map: string;
  epic_link_field: string;
  epic_name_field: string;
  /** Campo da sprint; vazio = o ambiente detecta em cada issue. */
  sprint_field: string;
  /** Campos do projeto na tela da issue (#68), na ordem do cadastro. */
  extra_fields: JiraExtraFieldForm[];
}

/** Um campo do projeto no formulário: ID do Jira e rótulo na tela. */
export interface JiraExtraFieldForm {
  id: string;
  label: string;
}

export const JIRA_BRANCH_PATTERN = "{prefix}/{key}-{slug}";
export const GITHUB_BRANCH_PATTERN = "{prefix}/{n}-{slug}";

/** O mapa padrão do hub (`ct_core::default_type_map`). */
export const DEFAULT_TYPE_MAP = "Epic=epic, Épico=epic, Bug=bug, Erro=bug";

/** Limite padrão e teto do limite de issues (`ct_core::DEFAULT_MAX_ISSUES`, `MAX_ISSUES_CEILING`). */
export const DEFAULT_MAX_ISSUES = 100;
export const MAX_ISSUES_CEILING = 5000;

export const EMPTY_JIRA: JiraForm = {
  jira_conn: "",
  jira_key: "",
  // Projeto novo: só a sprint ativa, o recorte que não precisa de JQL.
  active_sprint_only: true,
  jql: "",
  max_issues: String(DEFAULT_MAX_ISSUES),
  gitlab_url: "",
  gitlab_conn: "",
  branch_pattern: "",
  attribution: true,
  type_map: DEFAULT_TYPE_MAP,
  epic_link_field: "",
  epic_name_field: "",
  sprint_field: "",
  extra_fields: [],
};

const ROLES: JiraTypeRole[] = ["epic", "issue", "bug", "chore", "ignore"];

/** Campos do rastreador GitLab no formulário (épico #460); a URL e a conexão da forja ficam em `jira.gitlab_*`. */
export interface GitlabTrackerForm {
  /** Caminho do projeto das issues (`grupo/projeto/app`); vazio = o do repositório. */
  path: string;
  /** Label que marca a issue como épico (vazio = `epic`). */
  epic_label: string;
  /** `label=papel`, separados por vírgula. */
  label_map: string;
  /** Filtro do sync: labels separadas por vírgula; vazio = todas as issues. */
  labels: string;
  /** Filtro do sync: título do milestone; vazio = qualquer um. */
  milestone: string;
  /** Limite de issues sincronizadas (as mais recentes). */
  max_issues: string;
}

/** Label de épico padrão do hub (`ct_core::DEFAULT_GITLAB_EPIC_LABEL`). */
export const DEFAULT_GITLAB_EPIC_LABEL = "epic";
/** O mapa de labels padrão do cadastro GitLab (`ct_core::tracker::default_label_map`). */
export const DEFAULT_LABEL_MAP = "bug=bug";

export const EMPTY_GITLAB_TRACKER: GitlabTrackerForm = {
  path: "",
  epic_label: DEFAULT_GITLAB_EPIC_LABEL,
  label_map: DEFAULT_LABEL_MAP,
  labels: "",
  milestone: "",
  max_issues: String(DEFAULT_MAX_ISSUES),
};

const LABEL_ROLES: GitlabLabelRole[] = ["bug", "chore", "ignore"];

export const isJira = (p: HubProject) => p.tracker?.kind === "jira";

/** O projeto tem as issues no GitLab (épico #460). */
export const isGitlabTracker = (p: Pick<HubProject, "tracker">) => p.tracker?.kind === "gitlab";

/**
 * As issues são lidas pelo ambiente de sync do projeto e sobem ao hub pelo
 * espelho: Jira e GitLab (`TrackerKind::synced_by_env`, #466). As do GitHub,
 * o hub lê sozinho.
 */
export const syncedByEnv = (p: Pick<HubProject, "tracker">) => p.tracker?.kind === "jira" || p.tracker?.kind === "gitlab";

export function gitlabTrackerOf(p: Pick<HubProject, "tracker">): GitlabTrackerConfig | null {
  return p.tracker?.kind === "gitlab" ? (p.tracker as GitlabTrackerConfig & { kind: "gitlab" }) : null;
}

/** O que as funções de rastreador e forja leem do projeto: `HubProject` ou o `Project` do ambiente. */
type Provider = Pick<HubProject, "tracker" | "forge">;

export function jiraOf(p: Pick<HubProject, "tracker">): JiraConfig | null {
  return p.tracker?.kind === "jira" ? (p.tracker as JiraConfig & { kind: "jira" }) : null;
}

export function gitlabOf(p: Pick<HubProject, "forge">): GitlabConfig | null {
  return p.forge?.kind === "gitlab" ? (p.forge as GitlabConfig & { kind: "gitlab" }) : null;
}

/** Nome da conexão GitHub padrão (`ct_core::provider::DEFAULT_GITHUB_CONNECTION`, #275), do descritor. */
export const DEFAULT_GITHUB_CONNECTION = providerOf("github").default_connection ?? "github";

/**
 * Conexão GitHub do projeto (#275): a do rastreador ou, sem ela, a da forja
 * (`ct_core::github_connection`, `projectRef`). `null` = nenhuma: vale a
 * conexão `github` padrão.
 */
export function githubConnOf(p: Provider): number | null {
  return projectRef(p, "github") ?? null;
}

/** `tracker` e `forge` do projeto GitHub (#275): a conexão escolhida nos dois; vazio = a padrão. */
export function githubParams(conn: string): { tracker: object; forge: object } {
  const connection = connectionId(conn);
  return { tracker: { kind: "github", connection }, forge: { kind: "github", connection } };
}

/**
 * Catálogo de campos próprios do Jira do projeto (#72), já ordenado por nome:
 * o que o ambiente de sync leu do `.config.yml` do jira-cli e publicou no
 * `tracker_status`. Vazio sem status, sem a seção ou com ambiente anterior.
 */
export function jiraFieldCatalog(p: Pick<HubProjectView, "tracker_status">): JiraFieldInfo[] {
  return p.tracker_status?.readiness.jira.custom_fields ?? [];
}

/** Teto de campos do projeto na tela da issue (`ct_core::MAX_JIRA_EXTRA_FIELDS`). */
export const MAX_EXTRA_FIELDS = 20;

/** Quantos campos do catálogo a busca mostra; acima disso, pede para refinar. */
export const FIELD_SEARCH_LIMIT = 50;

/** ID de campo próprio do Jira (`customfield_10099`). */
export const CUSTOMFIELD_ID = /^customfield_\d+$/i;

/** Texto para busca: sem acentos e em minúsculas. */
export const searchText = (s: string) =>
  s
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .trim();

/**
 * Campos do catálogo cujo nome ou ID contém `query` (sem diferenciar
 * maiúsculas nem acentos), na ordem do catálogo, até `limit`; `more` = quantos
 * ficaram de fora.
 */
export function searchJiraFields(
  catalog: readonly JiraFieldInfo[],
  query: string,
  limit = FIELD_SEARCH_LIMIT,
): { options: JiraFieldInfo[]; more: number } {
  const q = searchText(query);
  const all = q ? catalog.filter((c) => searchText(c.name).includes(q) || c.id.toLowerCase().includes(q)) : [...catalog];
  return { options: all.slice(0, limit), more: Math.max(0, all.length - limit) };
}

/** O campo do catálogo com o ID (sem diferenciar maiúsculas). */
export const catalogField = (catalog: readonly JiraFieldInfo[], id: string): JiraFieldInfo | undefined => {
  const k = id.trim().toLowerCase();
  return k ? catalog.find((c) => c.id.toLowerCase() === k) : undefined;
};

/**
 * O ID que o texto digitado na combobox (sem escolher uma opção) representa:
 * sem catálogo, o próprio texto; com catálogo, o campo cujo ID ou nome é
 * exatamente o texto (nome só se único), ou o texto que parece um ID
 * (`customfield_…`) fora do catálogo. Senão, vazio.
 */
export function typedFieldId(catalog: readonly JiraFieldInfo[], text: string): string {
  const t = text.trim();
  if (!t || catalog.length === 0) return t;
  const byId = catalogField(catalog, t);
  if (byId) return byId.id;
  const q = searchText(t);
  const byName = catalog.filter((c) => searchText(c.name) === q);
  if (byName.length === 1) return byName[0].id;
  return CUSTOMFIELD_ID.test(t) ? t : "";
}

/**
 * Erro de cada linha dos campos do projeto, para mostrar junto dela:
 * repetido ou só uma das metades preenchida. A linha toda vazia só é
 * recusada ao salvar (`extraFieldsParam`).
 */
export function extraFieldErrors(rows: readonly JiraExtraFieldForm[]): (string | null)[] {
  const first = new Map<string, number>();
  return rows.map((r, i) => {
    const id = r.id.trim();
    const label = r.label.trim();
    if (id) {
      const k = id.toLowerCase();
      const at = first.get(k);
      if (at !== undefined) return `Campo repetido: ${id} já está na linha ${at + 1}.`;
      first.set(k, i);
    }
    if (id && !label) return "Informe o rótulo na tela.";
    if (!id && label) return "Escolha um campo da lista ou digite o ID (customfield_…).";
    return null;
  });
}

/**
 * `extra_fields` do cadastro, com as mesmas regras do hub
 * (`validate_jira_extra_fields`): ID e rótulo preenchidos, sem ID repetido e
 * no máximo `MAX_EXTRA_FIELDS`.
 */
export function extraFieldsParam(
  rows: readonly JiraExtraFieldForm[],
): { fields: JiraExtraFieldForm[] } | { error: string } {
  if (rows.length > MAX_EXTRA_FIELDS) {
    return { error: `campos do projeto: no máximo ${MAX_EXTRA_FIELDS} campos na tela da issue (${rows.length} informados)` };
  }
  const seen = new Set<string>();
  const fields: JiraExtraFieldForm[] = [];
  for (const [i, r] of rows.entries()) {
    const id = r.id.trim();
    const label = r.label.trim();
    const n = i + 1;
    if (!id) return { error: `campos do projeto: informe o campo do Jira na linha ${n} (ex.: customfield_10099)` };
    if (!label) return { error: `campos do projeto: informe o rótulo na tela do campo ${id} (linha ${n})` };
    if (seen.has(id.toLowerCase())) return { error: `campos do projeto: o campo ${id} aparece mais de uma vez (linha ${n})` };
    seen.add(id.toLowerCase());
    fields.push({ id, label });
  }
  return { fields };
}

/** Os campos do projeto mudaram (espaços à parte)? */
export const extraFieldsChanged = (a: readonly JiraExtraFieldForm[], b: readonly JiraExtraFieldForm[]) =>
  a.length !== b.length || a.some((r, i) => r.id.trim() !== b[i].id.trim() || r.label.trim() !== b[i].label.trim());

/** `Tipo=papel, ...` → mapa; erro com o trecho inválido. */
export function parseTypeMap(s: string): { map: Record<string, JiraTypeRole> } | { error: string } {
  const map: Record<string, JiraTypeRole> = {};
  for (const part of s.split(",").map((p) => p.trim()).filter(Boolean)) {
    const i = part.lastIndexOf("=");
    const name = i > 0 ? part.slice(0, i).trim() : "";
    const role = (i > 0 ? part.slice(i + 1).trim().toLowerCase() : "") as JiraTypeRole;
    if (!name || !ROLES.includes(role)) {
      return { error: `mapa de tipos: "${part}" (use Tipo=papel, com papel ${ROLES.join(", ")})` };
    }
    map[name] = role;
  }
  return { map };
}

export const typeMapText = (m: Record<string, JiraTypeRole | undefined>) =>
  Object.entries(m)
    .map(([k, v]) => `${k}=${v}`)
    .join(", ");

/**
 * Nome de exemplo do padrão de branch (como o `branch_from_pattern` do
 * daemon): `{prefix}` = feat, `{n}` = 5450, `{key}` = a chave e `{slug}` do
 * título de exemplo. `null` se o padrão tem marcador desconhecido ou não tem
 * `{n}` nem `{key}` (o hub recusa).
 */
export function branchPreview(pattern: string, key: string | null): string | null {
  const markers = [...pattern.matchAll(/\{([^}]*)\}/g)].map((m) => m[1]);
  if (markers.some((m) => !["prefix", "n", "key", "slug"].includes(m))) return null;
  if (!markers.includes("n") && !markers.includes("key")) return null;
  return pattern
    .replaceAll("{prefix}", "feat")
    .replaceAll("{n}", "5450")
    .replaceAll("{key}", key ? `${key}-5450` : "5450")
    .replaceAll("{slug}", "portar-o-plugin");
}

/**
 * A conexão escolhida no formulário (o id do seletor): `null` = nenhuma. Com
 * ela, o projeto não leva URL nem comando de credencial.
 */
export function connectionId(v: string): number | null {
  const n = Number(v.trim());
  return v.trim() && Number.isInteger(n) && n > 0 ? n : null;
}

/** Parâmetros `tracker` e `forge` de `hub.projects.add|update`. */
export function providerParams(f: JiraForm): { tracker: object; forge: object } | { error: string } {
  // URL e credencial vêm da conexão (#238): o projeto só diz qual.
  const jiraConn = connectionId(f.jira_conn);
  if (jiraConn === null) return { error: "escolha a conexão do Jira (Hub › Conexões)" };
  const gitlabConn = connectionId(f.gitlab_conn);
  if (gitlabConn === null) return { error: "escolha a conexão do GitLab (Hub › Conexões)" };
  const tm = parseTypeMap(f.type_map);
  if ("error" in tm) return tm;
  const extra = extraFieldsParam(f.extra_fields);
  if ("error" in extra) return extra;
  const max = Number(f.max_issues.trim());
  if (!f.active_sprint_only) {
    if (!f.jql.trim()) return { error: 'informe o JQL do sync ou marque "Sincronizar somente a sprint ativa"' };
    if (!Number.isInteger(max) || max < 1 || max > MAX_ISSUES_CEILING) {
      return { error: `limite de issues sincronizadas: use um número de 1 a ${MAX_ISSUES_CEILING}` };
    }
  }
  return {
    tracker: {
      kind: "jira",
      project_key: f.jira_key.trim(),
      active_sprint_only: f.active_sprint_only,
      // Com a sprint ativa, o JQL e o limite são ignorados pelo sync; vão como estão.
      jql: f.jql.trim(),
      max_issues: Number.isInteger(max) && max >= 1 && max <= MAX_ISSUES_CEILING ? max : DEFAULT_MAX_ISSUES,
      connection: jiraConn,
      epic_link_field: f.epic_link_field.trim(),
      epic_name_field: f.epic_name_field.trim(),
      sprint_field: f.sprint_field.trim(),
      type_map: tm.map,
      extra_fields: extra.fields,
    },
    forge: { kind: "gitlab", clone_url: f.gitlab_url.trim(), connection: gitlabConn },
  };
}

/** Formulário preenchido com o cadastro (edição). */
export function jiraFormOf(p: HubProject): JiraForm {
  const j = jiraOf(p);
  const g = gitlabOf(p);
  return {
    jira_conn: j?.connection !== undefined ? String(j.connection) : "",
    jira_key: j?.project_key ?? "",
    // Cadastro anterior ao modo: sem os campos (JQL com limite 100).
    active_sprint_only: j?.active_sprint_only ?? false,
    jql: j?.jql ?? "",
    max_issues: String(j?.max_issues ?? DEFAULT_MAX_ISSUES),
    gitlab_url: g?.clone_url ?? "",
    gitlab_conn: g?.connection !== undefined ? String(g.connection) : "",
    branch_pattern: p.branch_pattern ?? "",
    attribution: p.attribution,
    type_map: j ? typeMapText(j.type_map) : DEFAULT_TYPE_MAP,
    epic_link_field: j?.epic_link_field ?? "",
    epic_name_field: j?.epic_name_field ?? "",
    // Hub anterior às sprints: sem o campo.
    sprint_field: j?.sprint_field ?? "",
    // Cadastro anterior aos campos do projeto: sem a lista.
    extra_fields: (j?.extra_fields ?? []).map(({ id, label }) => ({ id, label })),
  };
}

/** `label=papel, ...` → mapa; erro com o trecho inválido. */
export function parseLabelMap(s: string): { map: Record<string, GitlabLabelRole> } | { error: string } {
  const map: Record<string, GitlabLabelRole> = {};
  for (const part of s.split(",").map((p) => p.trim()).filter(Boolean)) {
    const i = part.lastIndexOf("=");
    const name = i > 0 ? part.slice(0, i).trim() : "";
    const role = (i > 0 ? part.slice(i + 1).trim().toLowerCase() : "") as GitlabLabelRole;
    if (!name || !LABEL_ROLES.includes(role)) {
      return { error: `mapa de labels: "${part}" (use label=papel, com papel ${LABEL_ROLES.join(", ")})` };
    }
    map[name] = role;
  }
  return { map };
}

export const labelMapText = (m: Record<string, GitlabLabelRole | undefined>) =>
  Object.entries(m)
    .map(([k, v]) => `${k}=${v}`)
    .join(", ");

/** Labels separadas por vírgula → lista sem vazios nem repetidas (sem diferenciar maiúsculas). */
export function parseLabels(s: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const l of s.split(",").map((x) => x.trim()).filter(Boolean)) {
    if (!seen.has(l.toLowerCase())) {
      seen.add(l.toLowerCase());
      out.push(l);
    }
  }
  return out;
}

/**
 * `tracker` e `forge` de `hub.projects.add|update` do projeto GitLab + GitLab
 * (épico #460). A conexão e o caminho do rastreador são os da forja: o
 * cadastro os herda quando vão vazios (o hub recusa um caminho diferente).
 */
export function gitlabParams(
  t: GitlabTrackerForm,
  gitlab_url: string,
  gitlab_conn: string,
): { tracker: object; forge: object } | { error: string } {
  const conn = connectionId(gitlab_conn);
  if (conn === null) return { error: "escolha a conexão do GitLab (Hub › Conexões)" };
  if (!gitlab_url.trim()) return { error: "informe a URL do repositório no GitLab" };
  const lm = parseLabelMap(t.label_map);
  if ("error" in lm) return lm;
  const max = Number(t.max_issues.trim());
  if (!Number.isInteger(max) || max < 1 || max > MAX_ISSUES_CEILING) {
    return { error: `limite de issues sincronizadas: use um número de 1 a ${MAX_ISSUES_CEILING}` };
  }
  return {
    tracker: {
      kind: "gitlab",
      path: t.path.trim().replace(/^\/+|\/+$/g, ""),
      epic_label: t.epic_label.trim() || DEFAULT_GITLAB_EPIC_LABEL,
      label_map: lm.map,
      labels: parseLabels(t.labels),
      milestone: t.milestone.trim(),
      max_issues: max,
      connection: conn,
    },
    forge: { kind: "gitlab", clone_url: gitlab_url.trim(), connection: conn },
  };
}

/** Formulário do rastreador GitLab preenchido com o cadastro (edição). */
export function gitlabTrackerFormOf(p: Pick<HubProject, "tracker">): GitlabTrackerForm {
  const g = gitlabTrackerOf(p);
  if (!g) return EMPTY_GITLAB_TRACKER;
  return {
    path: g.path ?? "",
    epic_label: g.epic_label || DEFAULT_GITLAB_EPIC_LABEL,
    label_map: labelMapText(g.label_map ?? {}),
    labels: (g.labels ?? []).join(", "),
    milestone: g.milestone ?? "",
    max_issues: String(g.max_issues ?? DEFAULT_MAX_ISSUES),
  };
}

/** Um item conferido pelo ambiente de sync, com a instrução quando falta. */
export interface ReadinessCheck {
  label: string;
  ok: boolean;
  /** O valor conferido (versão), quando há. */
  value?: string;
  /** O que fazer no ambiente, quando não está ok. */
  fix?: string;
}

/**
 * O que o ambiente de sync conferiu (§8.4), na ordem em que uma falha
 * impede a seguinte, com a instrução de configuração de cada item que falta.
 * No rastreador GitLab (`tracker` = `"gitlab"`, #466) não há jira-cli: a
 * lista do Jira vem vazia, e a do GitLab confere também o escopo `api` do
 * token, com que as sessões criam issues pelo glab.
 */
export function readinessChecks(
  r: TrackerReadiness,
  tracker: "jira" | "gitlab" = "jira",
): { jira: ReadinessCheck[]; gitlab: ReadinessCheck[] } {
  // Credencial e URL vêm da conexão (#238), de qualquer fonte (secret,
  // comando ou arquivo, #274): a instrução fala da conexão, não do comando.
  const credFix = (kind: string) =>
    `confira a credencial da conexão do ${kind} (Hub › Conexões) ou a sobrescrita dela no ambiente; ` +
    "se for um comando, rode-o num terminal do ambiente (o cache do gpg-agent pode ter expirado)";
  // O laço usa o token em cache sem resolver de novo (#236); "Buscar issues
  // agora" resolve de novo (#268).
  const cached = (c: boolean | undefined) => (c ? 'token em cache; "Buscar issues agora" resolve de novo' : undefined);
  const gitlab: ReadinessCheck[] = [
    {
      label: "glab instalado",
      ok: r.gitlab.cli !== null,
      value: r.gitlab.cli ?? undefined,
      fix: "instale o glab no ambiente (ou aponte glab_bin no config.toml do ctowerd)",
    },
    {
      label: "credencial do GitLab ok",
      ok: r.gitlab.credential_ok,
      value: cached(r.gitlab.credential_cached),
      fix: credFix("GitLab"),
    },
    {
      label: "API do GitLab ok",
      ok: r.gitlab.api_ok,
      fix: "confira o token da credencial da conexão do GitLab e o host da conexão",
    },
  ];
  if (tracker === "gitlab") {
    gitlab.push({
      label: "token do GitLab com o escopo api",
      // `null`/ausente: o GitLab não diz os escopos do token (não impede).
      ok: r.gitlab.api_ok && r.gitlab.api_scope !== false,
      value: r.gitlab.api_ok && r.gitlab.api_scope == null ? "escopos não conferidos" : undefined,
      fix: "gere um token com o escopo api (as sessões criam issues pelo glab) e ponha-o na credencial da conexão do GitLab",
    });
    return { jira: [], gitlab };
  }
  return {
    gitlab,
    jira: [
      {
        label: "jira-cli instalado",
        ok: r.jira.cli !== null,
        value: r.jira.cli ?? undefined,
        fix: "instale o jira-cli no ambiente (ou aponte jira_bin no config.toml do ctowerd)",
      },
      {
        label: ".config.yml do jira-cli presente",
        ok: r.jira.config_present,
        fix: 'rode "jira init" num terminal do ambiente',
      },
      {
        label: "servidor do .config.yml é o da conexão do Jira",
        ok: r.jira.server_matches,
        fix: 'rode "jira init" de novo com o servidor da conexão do Jira',
      },
      {
        label: "credencial do Jira ok",
        ok: r.jira.credential_ok,
        value: cached(r.jira.credential_cached),
        fix: credFix("Jira"),
      },
      {
        label: "jira me ok",
        ok: r.jira.me_ok,
        value: r.jira.server_version ? `Jira ${r.jira.server_version}` : undefined,
        fix: "confira o usuário do .config.yml e o token da credencial da conexão do Jira",
      },
    ],
  };
}

/**
 * Prontidão do ambiente para iniciar uma sessão num projeto Jira + GitLab
 * (spec §9.3, #351) ou GitLab + GitLab (#466), pelo `env.info.trackers` do
 * ambiente escolhido: `null` se o projeto é GitHub ou se está tudo pronto; `unknown` se o ambiente
 * ainda não conferiu (ou é anterior à #349); senão, os itens que faltam. A
 * sessão não é recusada: só avisa.
 */
export function sessionReadiness(
  p: Provider & { gh_owner: string; gh_repo: string },
  trackers: readonly TrackerReadiness[] | undefined,
): { unknown: true } | { unknown: false; missing: ReadinessCheck[]; errors: string[] } | null {
  const kind = p.tracker?.kind;
  if (kind !== "jira" && kind !== "gitlab") return null;
  const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
  const r = trackers?.find((t) => same(t.owner, p.gh_owner) && same(t.repo, p.gh_repo));
  if (!r) return { unknown: true };
  const c = readinessChecks(r, kind);
  const missing = [...c.jira, ...c.gitlab].filter((x) => !x.ok);
  if (missing.length === 0) return null;
  const errors = [r.jira.error, r.gitlab.error].filter((e): e is string => !!e);
  return { unknown: false, missing, errors };
}
