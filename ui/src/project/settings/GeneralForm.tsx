import { useTower } from "../../state/tower";
import { useHubConnections } from "../../hub/useConnections";
import {
  GITLAB_TRACKER_PROTOCOL,
  JIRA_PROTOCOL,
  hubSupportsGitlabTracker,
  hubSupportsJira,
  kindOf,
  type CodeHostForm,
  type IssueHostForm,
} from "../../hub/tracker";
import type { JiraFieldInfo } from "../../protocol/hub-gen";
import type { ProjectForm } from "./form";
import { GithubFields, GitlabFields, GitlabTrackerFields, JiraFields } from "./TrackerForm";

/**
 * Os dois repositórios do projeto, cada um com os campos dele. Na edição o
 * tipo não muda (o hub recusa): os seletores só mostram o atual.
 */
export function GeneralForm({
  form: f,
  onChange,
  prefix,
  withUrl,
  jiraCatalog,
}: {
  form: ProjectForm;
  onChange: (f: ProjectForm) => void;
  prefix: string;
  /** Cadastro: pede a URL e escolhe o tipo; na edição, só mostra. */
  withUrl: boolean;
  /** Catálogo de campos do Jira do projeto (#72), na edição. */
  jiraCatalog?: readonly JiraFieldInfo[];
}) {
  const { hub } = useTower();
  // Hub anterior ao protocolo 1.5 (épico #353) não cadastra Jira + GitLab (ignora `tracker` e `forge`).
  const protocol = hub.info?.protocol ?? null;
  const jiraOk = hubSupportsJira(protocol);
  // O rastreador GitLab (épico #460) é do protocolo 1.39.
  const gitlabTrackerOk = hubSupportsGitlabTracker(protocol);
  const kind = kindOf(f.code, f.issues);
  // As conexões do cadastro (#238): o projeto escolhe a dele, sem URL nem credencial.
  const { connections } = useHubConnections();
  return (
    <>
      <div className="field">
        <label htmlFor={`${prefix}-code`}>Repositório do código-fonte</label>
        <select
          id={`${prefix}-code`}
          value={f.code}
          disabled={!withUrl}
          onChange={(e) => onChange({ ...f, code: e.target.value as CodeHostForm })}
        >
          <option value="github">GitHub</option>
          <option value="gitlab" disabled={withUrl && !jiraOk}>
            GitLab
          </option>
        </select>
      </div>
      <div className="field">
        <label htmlFor={`${prefix}-issues`}>Repositório de demandas (issues)</label>
        <select
          id={`${prefix}-issues`}
          value={f.issues}
          disabled={!withUrl}
          onChange={(e) => onChange({ ...f, issues: e.target.value as IssueHostForm })}
        >
          <option value="github">GitHub</option>
          <option value="jira" disabled={withUrl && !jiraOk}>
            Jira
          </option>
          <option value="gitlab" disabled={withUrl && !gitlabTrackerOk}>
            GitLab
          </option>
        </select>
      </div>
      {withUrl && !jiraOk && (
        <p className="start-error hub-wide" role="note">
          O hub (protocolo {protocol}) não suporta Jira/GitLab; atualize o hub para {JIRA_PROTOCOL}+.
        </p>
      )}
      {withUrl && !kind && (
        <p className="start-error hub-wide" role="note">
          Combinação ainda não suportada: use GitHub + GitHub, GitLab + Jira ou GitLab + GitLab.
          {!gitlabTrackerOk && ` Issues no GitLab pedem o hub ${GITLAB_TRACKER_PROTOCOL}+ (este é o ${protocol}).`}
        </p>
      )}
      {withUrl && f.code === "github" && (
        <div className="field hub-wide">
          <label htmlFor={`${prefix}-url`}>URL do GitHub</label>
          <input
            id={`${prefix}-url`}
            type="text"
            placeholder="https://github.com/owner/repo"
            value={f.url}
            onChange={(e) => onChange({ ...f, url: e.target.value })}
          />
        </div>
      )}
      {kind === "github" && <GithubFields form={f} onChange={onChange} prefix={prefix} connections={connections} />}
      {f.code === "gitlab" && <GitlabFields form={f} onChange={onChange} prefix={prefix} connections={connections} />}
      {kind === "gitlab" && <GitlabTrackerFields form={f} onChange={onChange} prefix={prefix} />}
      {f.issues === "jira" && (
        <JiraFields form={f} onChange={onChange} prefix={prefix} catalog={jiraCatalog} connections={connections} />
      )}
      <div className="field">
        <label htmlFor={`${prefix}-name`}>Nome{withUrl ? " (opcional)" : ""}</label>
        <input id={`${prefix}-name`} type="text" value={f.name} onChange={(e) => onChange({ ...f, name: e.target.value })} />
      </div>
      <div className="field">
        <label htmlFor={`${prefix}-base`}>Branch base{withUrl ? " (padrão develop)" : ""}</label>
        <input
          id={`${prefix}-base`}
          type="text"
          value={f.base_branch}
          onChange={(e) => onChange({ ...f, base_branch: e.target.value })}
        />
      </div>
      <div className="field">
        <label htmlFor={`${prefix}-prot`}>Protegidas{withUrl ? " (padrão develop, main, master)" : ""}</label>
        <input
          id={`${prefix}-prot`}
          type="text"
          placeholder="develop, main"
          value={f.protected}
          onChange={(e) => onChange({ ...f, protected: e.target.value })}
        />
      </div>
    </>
  );
}
