import {
  DEFAULT_GITLAB_EPIC_LABEL,
  DEFAULT_LABEL_MAP,
  DEFAULT_MAX_ISSUES,
  GITHUB_BRANCH_PATTERN,
  JIRA_BRANCH_PATTERN,
  MAX_ISSUES_CEILING,
  branchPreview,
  type GitlabTrackerForm,
  type JiraForm,
} from "../../hub/tracker";
import type { JiraFieldInfo } from "../../protocol/hub-gen";
import type { Connection, ProviderKind } from "../../protocol/gen";
import { connectionLabel, connectionsOfKind } from "../../hub/connections";
import { providerOf } from "../../hub/providers";
import type { ProjectForm } from "./form";
import { JiraExtraFields } from "./JiraExtraFields";

interface FieldsProps {
  form: ProjectForm;
  onChange: (f: ProjectForm) => void;
  prefix: string;
  /** Conexões do hub (`hub.connections.list`); `null` = ainda não carregou ou web. */
  connections?: Connection[] | null;
}

/**
 * Seletor da conexão do projeto (#238): a URL e a credencial vêm dela. Sem
 * conexão do tipo, aponta a tela de Conexões. No tipo com conexão padrão
 * (o GitHub, #275), a escolha é opcional: vazio = a padrão.
 */
function ConnectionSelect({
  id,
  kind,
  value,
  connections,
  onChange,
}: {
  id: string;
  kind: ProviderKind;
  value: string;
  connections: Connection[] | null | undefined;
  onChange: (v: string) => void;
}) {
  const { label: kindLabel, default_connection: fallback } = providerOf(kind);
  const label = `Conexão do ${kindLabel}`;
  if (connections === null || connections === undefined) {
    return (
      <div className="field hub-wide">
        <span className="label">{label}</span>
        <span className="muted hint">Conexões indisponíveis aqui: cadastre e escolha o projeto pelo app desktop.</span>
      </div>
    );
  }
  const options = connectionsOfKind(connections, kind);
  // Conexão que o projeto usa e que sumiu do hub: mostra o id, para não perder o valor sem aviso.
  const missing = value && !options.some((c) => String(c.id) === value);
  return (
    <div className="field hub-wide">
      <label htmlFor={id}>{label}</label>
      <select id={id} value={value} aria-describedby={`${id}-hint`} onChange={(e) => onChange(e.target.value)}>
        <option value="">
          {fallback ? `Padrão (conexão ${fallback})` : options.length ? "Escolha uma conexão" : "Nenhuma conexão do tipo"}
        </option>
        {options.map((c) => (
          <option key={c.id} value={String(c.id)}>
            {connectionLabel(c)}
          </option>
        ))}
        {missing && <option value={value}>Conexão {value} (não existe mais no hub)</option>}
      </select>
      <span id={`${id}-hint`} className="hint muted">
        {fallback
          ? `O token do ${kindLabel} vem da conexão; sem escolha, da conexão ${fallback}. Crie ou edite conexões em Hub › Conexões.`
          : options.length
            ? "A URL e a credencial vêm da conexão. Crie ou edite conexões em Hub › Conexões."
            : `Cadastre uma conexão do ${kindLabel} em Hub › Conexões antes de salvar o projeto.`}
      </span>
    </div>
  );
}

/** Campo de texto do Jira + GitLab, guardado em `f.jira`. */
function JiraText({
  form,
  onChange,
  prefix,
  k,
  label,
  placeholder = "",
  wide = false,
  hint = "",
}: FieldsProps & { k: keyof JiraForm; label: string; placeholder?: string; wide?: boolean; hint?: string }) {
  return (
    <div className={`field${wide ? " hub-wide" : ""}`}>
      <label htmlFor={`${prefix}-${k}`}>{label}</label>
      <input
        id={`${prefix}-${k}`}
        type="text"
        placeholder={placeholder}
        value={String(form.jira[k])}
        aria-describedby={hint ? `${prefix}-${k}-hint` : undefined}
        onChange={(e) => onChange({ ...form, jira: { ...form.jira, [k]: e.target.value } })}
      />
      {hint && (
        <span id={`${prefix}-${k}-hint`} className="hint muted">
          {hint}
        </span>
      )}
    </div>
  );
}

/** Conexão do GitHub do projeto (#275), para o rastreador e a forja. */
export function GithubFields(p: FieldsProps) {
  return (
    <ConnectionSelect
      id={`${p.prefix}-github_conn`}
      kind="github"
      value={p.form.github_conn}
      connections={p.connections}
      onChange={(github_conn) => p.onChange({ ...p.form, github_conn })}
    />
  );
}

/** Campos do GitLab (#348): a URL de clone e a conexão (host e credencial). */
export function GitlabFields(p: FieldsProps) {
  return (
    <>
      <JiraText {...p} k="gitlab_url" label="URL do repositório no GitLab (HTTPS ou SSH)" placeholder="https://gitlab.exemplo.com/grupo/projeto.git" wide />
      <ConnectionSelect
        id={`${p.prefix}-gitlab_conn`}
        kind="gitlab"
        value={p.form.jira.gitlab_conn}
        connections={p.connections}
        onChange={(gitlab_conn) => p.onChange({ ...p.form, jira: { ...p.form.jira, gitlab_conn } })}
      />
    </>
  );
}

/** Campo de texto do rastreador GitLab, guardado em `f.gitlab`. */
function GitlabText({
  form,
  onChange,
  prefix,
  k,
  label,
  placeholder = "",
  wide = false,
  hint = "",
  type = "text",
}: FieldsProps & {
  k: keyof GitlabTrackerForm;
  label: string;
  placeholder?: string;
  wide?: boolean;
  hint?: string;
  type?: "text" | "number";
}) {
  const id = `${prefix}-gl_${k}`;
  return (
    <div className={`field${wide ? " hub-wide" : ""}`}>
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        type={type}
        {...(type === "number" ? { min: 1, max: MAX_ISSUES_CEILING, step: 1 } : {})}
        placeholder={placeholder}
        value={form.gitlab[k]}
        aria-describedby={hint ? `${id}-hint` : undefined}
        onChange={(e) => onChange({ ...form, gitlab: { ...form.gitlab, [k]: e.target.value } })}
      />
      {hint && (
        <span id={`${id}-hint`} className="hint muted">
          {hint}
        </span>
      )}
    </div>
  );
}

/**
 * Campos do rastreador GitLab (épico #460), depois da URL e da conexão do
 * repositório (`GitlabFields`): as issues são as do próprio repositório, e o
 * épico é a issue com a label de épico (o GitLab Free não tem Epics).
 */
export function GitlabTrackerFields(p: FieldsProps) {
  const { form: f, prefix } = p;
  return (
    <>
      <GitlabText
        {...p}
        k="path"
        label="Projeto das issues (opcional)"
        placeholder="vazio = o do repositório (grupo/projeto)"
        wide
        hint="As issues têm de ser do próprio repositório: vazio, vale o caminho dele; outro caminho o hub recusa."
      />
      <GitlabText
        {...p}
        k="epic_label"
        label="Label de épico"
        placeholder={DEFAULT_GITLAB_EPIC_LABEL}
        hint="A issue com esta label é o épico; as sub-issues são os itens filhos dela."
      />
      <GitlabText
        {...p}
        k="label_map"
        label="Mapa de labels (label=papel)"
        placeholder={DEFAULT_LABEL_MAP}
        hint="Papéis: bug, chore ou ignore. Labels fora do mapa não mudam nada."
      />
      <GitlabText
        {...p}
        k="labels"
        label="Filtro do sync: labels (opcional)"
        placeholder="ex.: time-a, backend"
        hint="Só as issues com todas estas labels, separadas por vírgula; vazio = todas."
      />
      <GitlabText {...p} k="milestone" label="Filtro do sync: milestone (opcional)" placeholder="título do milestone" />
      <GitlabText
        {...p}
        k="max_issues"
        label="Limite de issues sincronizadas"
        type="number"
        hint={`Só as ${f.gitlab.max_issues.trim() || DEFAULT_MAX_ISSUES} issues mais recentes do filtro (por atualização) ficam no Control Tower, além das que têm work item. Padrão ${DEFAULT_MAX_ISSUES}, máximo ${MAX_ISSUES_CEILING}.`}
      />
      <p id={`${prefix}-gl-note`} className="muted hint hub-wide">
        Branch das sessões: <span className="mono">{GITHUB_BRANCH_PATTERN}</span> (o número da issue do GitLab). O hub
        não alcança o GitLab: a conexão diz onde e com qual credencial, e o ambiente de sync confere tudo no primeiro
        ciclo e relata aqui.
      </p>
    </>
  );
}

/**
 * Campos do Jira (#348), com o padrão de branch e a atribuição do projeto
 * Jira + GitLab. Credenciais: só o comando, que roda no ambiente; a senha
 * e o token nunca passam pelo hub.
 */
export function JiraFields({
  catalog = [],
  ...p
}: FieldsProps & {
  /** Catálogo de campos do Jira do projeto (#72); vazio no cadastro novo. */
  catalog?: readonly JiraFieldInfo[];
}) {
  const { form: f, onChange, prefix } = p;
  const j = f.jira;
  const setJ = (patch: Partial<JiraForm>) => onChange({ ...f, jira: { ...j, ...patch } });
  const pattern = j.branch_pattern.trim() || JIRA_BRANCH_PATTERN;
  const preview = branchPreview(pattern, j.jira_key.trim().toUpperCase() || "PROJ");
  return (
    <>
      <ConnectionSelect
        id={`${prefix}-jira_conn`}
        kind="jira"
        value={j.jira_conn}
        connections={p.connections}
        onChange={(jira_conn) => setJ({ jira_conn })}
      />
      <JiraText {...p} k="jira_key" label="Chave do projeto no Jira" placeholder="PROJ" />
      <div className="field hub-wide">
        <label className="ctl" htmlFor={`${prefix}-active_sprint_only`}>
          <input
            id={`${prefix}-active_sprint_only`}
            type="checkbox"
            checked={j.active_sprint_only}
            aria-describedby={`${prefix}-active_sprint_only-hint`}
            onChange={(e) => setJ({ active_sprint_only: e.target.checked })}
          />
          Sincronizar somente a sprint ativa
        </label>
        <span id={`${prefix}-active_sprint_only-hint`} className="hint muted">
          {j.active_sprint_only
            ? "O sync traz só as issues das sprints abertas do projeto (sprint in openSprints()), sem limite de quantidade."
            : "Desmarcado, informe o JQL do que sincronizar e o limite de issues."}
        </span>
      </div>
      {!j.active_sprint_only && (
        <>
          <JiraText
            {...p}
            k="jql"
            label="JQL do sync"
            placeholder="ex.: labels = minha-equipe AND updated >= -90d"
            wide
            hint="Obrigatório: o que é sincronizado do projeto (o primeiro sync lê issue por issue). Mudar o filtro remove do Control Tower as issues que saem dele, exceto as com work item (e os épicos delas)."
          />
          <div className="field">
            <label htmlFor={`${prefix}-max_issues`}>Limite de issues sincronizadas</label>
            <input
              id={`${prefix}-max_issues`}
              type="number"
              min={1}
              max={MAX_ISSUES_CEILING}
              step={1}
              value={j.max_issues}
              aria-describedby={`${prefix}-max_issues-hint`}
              onChange={(e) => setJ({ max_issues: e.target.value })}
            />
            <span id={`${prefix}-max_issues-hint`} className="hint muted">
              Só as {j.max_issues.trim() || DEFAULT_MAX_ISSUES} issues mais recentes do JQL (por atualização) ficam no
              Control Tower, além das que têm work item. Padrão {DEFAULT_MAX_ISSUES}, máximo {MAX_ISSUES_CEILING}.
            </span>
          </div>
        </>
      )}
      <div className="field">
        <label htmlFor={`${prefix}-branch_pattern`}>Padrão de branch</label>
        <input
          id={`${prefix}-branch_pattern`}
          type="text"
          placeholder={JIRA_BRANCH_PATTERN}
          value={j.branch_pattern}
          aria-describedby={`${prefix}-bp-prev`}
          onChange={(e) => setJ({ branch_pattern: e.target.value })}
        />
        <span id={`${prefix}-bp-prev`} className="hint muted">
          {preview ? (
            <>
              Prévia: <span className="mono">{preview}</span>
            </>
          ) : (
            "Padrão inválido: use {prefix}, {n}, {key} e {slug}, com {n} ou {key}."
          )}
        </span>
      </div>
      <div className="field">
        <label className="ctl" htmlFor={`${prefix}-attr`}>
          <input
            id={`${prefix}-attr`}
            type="checkbox"
            checked={j.attribution}
            onChange={(e) => setJ({ attribution: e.target.checked })}
          />
          Linhas de atribuição nos commits e MRs
        </label>
      </div>
      <JiraText {...p} k="type_map" label="Mapa de tipos do Jira (Tipo=papel)" placeholder="Epic=epic, Bug=bug" wide />
      <JiraText {...p} k="epic_link_field" label="Campo do Epic Link (opcional)" placeholder="customfield_10601" />
      <JiraText {...p} k="epic_name_field" label="Campo do Epic Name (opcional)" placeholder="customfield_10604" />
      <JiraText
        {...p}
        k="sprint_field"
        label="Campo da sprint (opcional)"
        placeholder="customfield_10600 (vazio = detectar)"
        hint="Permite filtrar a árvore e o quadro por sprint. Vazio = o ambiente procura o campo de sprint em cada issue."
      />
      <JiraExtraFields
        prefix={prefix}
        rows={j.extra_fields}
        catalog={catalog}
        onChange={(extra_fields) => setJ({ extra_fields })}
      />
      <p className="muted hint hub-wide">
        O hub não alcança o Jira nem o GitLab: a conexão diz onde e com qual credencial, e o ambiente de sync confere
        tudo no primeiro ciclo e relata aqui.
      </p>
    </>
  );
}
