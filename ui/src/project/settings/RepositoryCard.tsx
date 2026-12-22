import { useState, type ReactNode } from "react";
import { useTower } from "../../state/tower";
import type { HubProjectView } from "../../protocol/hub-gen";
import type { Connection } from "../../protocol/gen";
import { connectionLabel } from "../../hub/connections";
import { useHubConnections } from "../../hub/useConnections";
import {
  DEFAULT_GITHUB_CONNECTION,
  GITHUB_BRANCH_PATTERN,
  JIRA_BRANCH_PATTERN,
  branchPreview,
  connectionId,
  githubConnOf,
  githubParams,
  gitlabOf,
  gitlabParams,
  gitlabTrackerFormOf,
  gitlabTrackerOf,
  hostsOf,
  isGitlabTracker,
  isJira,
  jiraFormOf,
  jiraOf,
  labelMapText,
  providerParams,
  DEFAULT_MAX_ISSUES,
  extraFieldsChanged,
  jiraFieldCatalog,
  type GitlabTrackerForm,
  type JiraForm,
} from "../../hub/tracker";
import { docsDirName, docsFormOf, docsPatch, docsText } from "../../hub/docs";
import { DocsForm } from "./DocsForm";
import { GeneralForm } from "./GeneralForm";
import { branches, type ProjectForm } from "./form";
import type { SettingsRun } from "./run";
import { syncText } from "./sync";

/** Formulário de edição do projeto, preenchido com o que o hub tem hoje. */
export function projectEditForm(p: HubProjectView): ProjectForm {
  const pr = p.project;
  return {
    ...hostsOf(isJira(pr) ? "jira" : isGitlabTracker(pr) ? "gitlab" : "github"),
    url: "",
    name: pr.name,
    base_branch: pr.base_branch,
    protected: pr.protected_branches.join(", "),
    jira: jiraFormOf(pr),
    gitlab: gitlabTrackerFormOf(pr),
    github_conn: String(githubConnOf(pr) ?? ""),
    docs: docsFormOf(pr),
  };
}

/**
 * Repositório do projeto: os dados de hoje e, com `editing`, o formulário de
 * edição (aberto pelo "Editar" de quem hospeda a seção).
 */
export function RepositoryCard({
  project: p,
  editing,
  onEditingChange,
  settings,
  order,
  now,
}: {
  project: HubProjectView;
  editing: boolean;
  onEditingChange: (editing: boolean) => void;
  settings: SettingsRun;
  /**
   * Posição na ordem entre projetos, só para ler: desde a #18 a ordem muda
   * só no índice de Projetos (arrastar, Alt+↑/↓, `useProjectOrder`), e os
   * ↑/↓ que ficavam aqui (no antigo Hub › Projetos) saíram.
   */
  order: { pos: number; total: number };
  now: number;
}) {
  const { hub } = useTower();
  const pr = p.project;
  const jira = jiraOf(pr);
  const gitlab = gitlabOf(pr);
  const glTracker = gitlabTrackerOf(pr);
  const sync = syncText(p.sync, now);
  const { connections } = useHubConnections();
  const syncName = pr.sync_env_id ? (p.assignments.find((a) => a.env_id === pr.sync_env_id)?.env_name ?? pr.sync_env_id) : null;
  return (
    <section className="hub-card" aria-labelledby={`pc-repo-${pr.id}`}>
      <div className="hub-card-head">
        <h3 id={`pc-repo-${pr.id}`}>Repositório</h3>
      </div>
      {editing ? (
        <RepositoryEdit project={p} settings={settings} onDone={() => onEditingChange(false)} />
      ) : (
        <dl className="hub-kv">
          {jira && (
            <>
              <div>
                <dt>Jira</dt>
                <dd>
                  {connText(jira.connection, connections)} · projeto <span className="mono">{jira.project_key}</span>
                  {jira.active_sprint_only ? (
                    <span className="hub-card-sub">Sync: somente a sprint ativa</span>
                  ) : (
                    <span className="hub-card-sub">
                      {jira.jql ? <span className="mono">JQL: {jira.jql}</span> : "Sem JQL (cadastro anterior)"}
                      {` · até ${jira.max_issues ?? DEFAULT_MAX_ISSUES} issues`}
                    </span>
                  )}
                </dd>
              </div>
              <div>
                <dt>Conexão do Jira</dt>
                <dd>{connText(jira.connection, connections)}</dd>
              </div>
              <div>
                <dt>GitLab</dt>
                <dd className="mono">{gitlab ? gitlab.clone_url || gitlab.path : "—"}</dd>
              </div>
              <div>
                <dt>Conexão do GitLab</dt>
                <dd>{connText(gitlab?.connection, connections)}</dd>
              </div>
              {(jira.extra_fields ?? []).length > 0 && (
                <div>
                  <dt>Campos na tela da issue</dt>
                  <dd>
                    {(jira.extra_fields ?? []).map((x, i) => (
                      <span key={x.id} className={i === 0 ? undefined : "hub-card-sub"}>
                        {x.label} <span className="mono muted">({x.id})</span>
                      </span>
                    ))}
                  </dd>
                </div>
              )}
              <div>
                <dt>Padrão de branch</dt>
                <dd>
                  <span className="mono">{pr.branch_pattern ?? JIRA_BRANCH_PATTERN}</span>
                  <span className="hub-card-sub">
                    ex.: <span className="mono">{branchPreview(pr.branch_pattern ?? JIRA_BRANCH_PATTERN, jira.project_key)}</span>
                    {pr.attribution ? "" : " · sem linhas de atribuição"}
                  </span>
                </dd>
              </div>
            </>
          )}
          {glTracker && (
            <>
              <div>
                <dt>GitLab</dt>
                <dd>
                  <span className="mono">{gitlab ? gitlab.clone_url || gitlab.path : "—"}</span>
                  <span className="hub-card-sub">
                    Issues de <span className="mono">{glTracker.path || gitlab?.path || `${pr.gh_owner}/${pr.gh_repo}`}</span>
                  </span>
                </dd>
              </div>
              <div>
                <dt>Conexão do GitLab</dt>
                <dd>{connText(gitlab?.connection ?? glTracker.connection, connections)}</dd>
              </div>
              <div>
                <dt>Épicos</dt>
                <dd>
                  issues com a label <span className="mono">{glTracker.epic_label}</span>
                  <span className="hub-card-sub">
                    Mapa de labels: {Object.keys(glTracker.label_map).length ? (
                      <span className="mono">{labelMapText(glTracker.label_map)}</span>
                    ) : (
                      "nenhuma"
                    )}
                  </span>
                </dd>
              </div>
              <div>
                <dt>Filtro do sync</dt>
                <dd>
                  {glTracker.labels.length || glTracker.milestone ? (
                    <span className="mono">
                      {[
                        glTracker.labels.length ? `labels: ${glTracker.labels.join(", ")}` : "",
                        glTracker.milestone ? `milestone: ${glTracker.milestone}` : "",
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                    </span>
                  ) : (
                    "todas as issues"
                  )}
                  <span className="hub-card-sub">{`até ${glTracker.max_issues ?? DEFAULT_MAX_ISSUES} issues`}</span>
                </dd>
              </div>
            </>
          )}
          {!jira && !glTracker && (
            <div>
              <dt>Conexão do GitHub</dt>
              <dd>{githubConnText(githubConnOf(pr), connections)}</dd>
            </div>
          )}
          {!jira && pr.branch_pattern && pr.branch_pattern !== GITHUB_BRANCH_PATTERN && (
            <div>
              <dt>Padrão de branch</dt>
              <dd className="mono">{pr.branch_pattern}</dd>
            </div>
          )}
          <div>
            <dt>Branch base</dt>
            <dd className="mono">{pr.base_branch}</dd>
          </div>
          <div>
            <dt>Protegidas</dt>
            <dd className="mono">{pr.protected_branches.join(", ")}</dd>
          </div>
          {pr.docs && (
            <div>
              <dt>Docs</dt>
              <dd>
                {docsText(pr.docs)}
                {pr.docs.enabled && hub.info?.docs_dir && (
                  <span className="hub-card-sub mono">
                    {hub.info.docs_dir}/{docsDirName(pr.gh_owner, pr.gh_repo)}
                  </span>
                )}
              </dd>
            </div>
          )}
          <div>
            <dt>Sincronização</dt>
            <dd>
              <span className="hub-dot" data-tone={sync.tone} aria-hidden="true" /> {sync.text}
              {jira && <span className="muted">{syncName ? ` · pelo ambiente de sync ${syncName}` : " · sem ambiente de sync"}</span>}
              {p.sync?.last_error && <span className="hub-card-sub">{p.sync.last_error}</span>}
            </dd>
          </div>
          <div>
            <dt>Ordem entre projetos</dt>
            <dd className="hub-order">
              <span className="mono">
                #{order.pos} de {order.total}
              </span>
            </dd>
          </div>
        </dl>
      )}
    </section>
  );
}

/** A conexão do projeto: nome e endereço, ou o aviso de cadastro anterior (sem conexão). */
function connText(id: number | undefined, connections: Connection[] | null): ReactNode {
  if (id === undefined) {
    return <span className="state-off">sem conexão (cadastro anterior): edite o projeto e escolha uma</span>;
  }
  const c = connections?.find((x) => x.id === id);
  return <span className="mono">{c ? connectionLabel(c) : `conexão ${id}`}</span>;
}

/** A conexão GitHub do projeto (#275): a escolhida ou a padrão. */
function githubConnText(id: number | null, connections: Connection[] | null): ReactNode {
  if (id === null) return <span className="muted">padrão (conexão {DEFAULT_GITHUB_CONNECTION})</span>;
  return connText(id, connections);
}

function RepositoryEdit({
  project: p,
  settings,
  onDone,
}: {
  project: HubProjectView;
  settings: SettingsRun;
  onDone: () => void;
}) {
  const pr = p.project;
  const [form, setForm] = useState(() => projectEditForm(p));
  const { api } = useTower();

  const update = async () => {
    const cur = p.project;
    const f = form;
    const patch: Record<string, unknown> = {
      ...(f.name.trim() && f.name.trim() !== cur.name ? { name: f.name.trim() } : {}),
      ...(f.base_branch.trim() && f.base_branch.trim() !== cur.base_branch ? { base_branch: f.base_branch.trim() } : {}),
      ...(branches(f.protected).join(",") !== cur.protected_branches.join(",")
        ? { protected_branches: branches(f.protected) }
        : {}),
    };
    if (isJira(cur)) {
      // Rastreador e forja vão inteiros quando algo deles mudou; o tipo e o
      // repositório não mudam (o hub recusa).
      const was = jiraFormOf(cur);
      const j = f.jira;
      const same = (keys: (keyof JiraForm)[]) => keys.every((k) => String(j[k]).trim() === String(was[k]).trim());
      if (
        !same(["jira_conn", "jira_key", "active_sprint_only", "jql", "max_issues", "type_map", "epic_link_field", "epic_name_field", "sprint_field", "gitlab_url", "gitlab_conn"]) ||
        extraFieldsChanged(j.extra_fields, was.extra_fields)
      ) {
        const pv = providerParams(j);
        if ("error" in pv) {
          settings.fail(pv.error);
          return;
        }
        Object.assign(patch, pv);
      }
      if (j.branch_pattern.trim() !== was.branch_pattern.trim()) patch.branch_pattern = j.branch_pattern.trim();
      if (j.attribution !== was.attribution) patch.attribution = j.attribution;
    } else if (isGitlabTracker(cur)) {
      // GitLab + GitLab (#460): rastreador e forja vão inteiros quando algo
      // deles mudou; o tipo e o repositório não mudam (o hub recusa).
      const was = gitlabTrackerFormOf(cur);
      const wasJ = jiraFormOf(cur);
      const g = f.gitlab;
      const same = (keys: (keyof GitlabTrackerForm)[]) => keys.every((k) => g[k].trim() === was[k].trim());
      if (
        !same(["path", "epic_label", "label_map", "labels", "milestone", "max_issues"]) ||
        f.jira.gitlab_url.trim() !== wasJ.gitlab_url.trim() ||
        f.jira.gitlab_conn.trim() !== wasJ.gitlab_conn.trim()
      ) {
        const gv = gitlabParams(g, f.jira.gitlab_url, f.jira.gitlab_conn);
        if ("error" in gv) {
          settings.fail(gv.error);
          return;
        }
        Object.assign(patch, gv);
      }
    } else if (connectionId(f.github_conn) !== githubConnOf(cur)) {
      // GitHub (#275): a conexão vai no rastreador e na forja.
      Object.assign(patch, githubParams(f.github_conn));
    }
    // Docs (#444): o objeto inteiro, se mudou; hub sem `docs` não recebe.
    const docs = docsPatch(f.docs, cur);
    if (docs) patch.docs = docs;
    if (Object.keys(patch).length === 0) {
      onDone();
      return;
    }
    const ok = await settings.run(async () => {
      await api.hubCall("hub.projects.update", { owner: cur.gh_owner, repo: cur.gh_repo, ...patch });
      return `${cur.gh_owner}/${cur.gh_repo} atualizado; os ambientes recebem no próximo pull.`;
    });
    if (ok) onDone();
  };

  return (
    <form
      className="env-form hub-card-form"
      aria-label={`Editar ${pr.name}`}
      onSubmit={(e) => {
        e.preventDefault();
        void update();
      }}
    >
      <GeneralForm form={form} onChange={setForm} prefix={`ep-${pr.id}`} withUrl={false} jiraCatalog={jiraFieldCatalog(p)} />
      <DocsForm form={form} onChange={setForm} prefix={`ep-${pr.id}`} />
      <div className="form-actions">
        <button type="button" className="btn" onClick={onDone}>
          Cancelar
        </button>
        <button type="submit" className="btn btn-primary" disabled={settings.busy}>
          {settings.busy ? "Salvando…" : "Salvar projeto"}
        </button>
      </div>
    </form>
  );
}
