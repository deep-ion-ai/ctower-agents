import { useState } from "react";
import { useTower } from "../../state/tower";
import type { HubProjectView, ProjectRenamed } from "../../protocol/hub-gen";
import { versionNewer } from "../../util/version";
import { isGitlabTracker, isJira } from "../../hub/tracker";
import { DesktopOnly } from "../../web/DesktopOnly";
import { keyOf } from "./form";
import type { SettingsRun } from "./run";

/** Hub que sabe trocar o repositório (`hub.projects.rename`, #423). */
export const RENAME_PROTOCOL = "1.36";

/** `owner/repo` de um texto, que pode ser a URL do GitHub. */
export function parseRepo(text: string): { owner: string; repo: string } | null {
  const m = /^(?:https?:\/\/github\.com\/|git@github\.com:)?([\w.-]+)\/([\w.-]+?)(?:\.git)?\/?$/i.exec(text.trim());
  return m ? { owner: m[1], repo: m[2] } : null;
}

/**
 * Trocar repositório (#423), na seção Geral dos projetos GitHub: para depois
 * de renomear ou transferir o repositório no GitHub. O histórico, as
 * atribuições, os secrets e os docs ficam. Se o hub já viu o nome novo, o
 * campo vem preenchido. `onRenamed` roda com a mensagem: o endereço desta
 * tela leva o nome antigo, que deixa de existir.
 */
export function RenameCard({
  project: p,
  settings,
  readOnly = false,
  onRenamed,
}: {
  project: HubProjectView;
  settings: SettingsRun;
  /** Web (épico #205): só o aviso. */
  readOnly?: boolean;
  onRenamed: (message: string) => void;
}) {
  const { api, hub } = useTower();
  const pr = p.project;
  const [target, setTarget] = useState<string | null>(null);
  if (isJira(pr) || isGitlabTracker(pr) || !hub.info || versionNewer(RENAME_PROTOCOL, hub.info.protocol)) return null;

  const key = keyOf(pr.gh_owner, pr.gh_repo);
  const moved = (hub.health?.moved ?? []).find((m) => keyOf(m.owner, m.repo) === key);
  const now = moved ? keyOf(moved.new_owner, moved.new_repo) : "";
  const id = `pc-ren-${pr.id}`;

  const rename = () => {
    const to = parseRepo(target ?? "");
    if (!to) return settings.fail("Informe o repositório novo como owner/repo ou pela URL do GitHub.");
    void settings.run(async () => {
      const r = await api.hubCall<ProjectRenamed>("hub.projects.rename", {
        owner: pr.gh_owner,
        repo: pr.gh_repo,
        new_owner: to.owner,
        new_repo: to.repo,
      });
      const message =
        `${r.previous} agora é ${keyOf(r.project.gh_owner, r.project.gh_repo)}; os ambientes recebem no próximo pull.` +
        (r.docs_note ? ` Docs: ${r.docs_note}.` : "");
      onRenamed(message);
      return message;
    });
  };

  return (
    <section className="hub-card" aria-labelledby={id}>
      <div className="hub-card-head">
        <h3 id={id}>Trocar repositório</h3>
      </div>
      {moved && (
        <p className="hub-card-msg" role="note">
          No GitHub, este repositório agora é <span className="mono">{now}</span>.
        </p>
      )}
      {target === null ? (
        <div className="hub-danger-row">
          <div className="hub-card-text">
            O repositório mudou de nome ou de dono no GitHub
            <span className="hub-card-sub">O histórico, as atribuições, os secrets, os docs e os clones continuam.</span>
          </div>
          {readOnly ? (
            <DesktopOnly labels="Trocar repositório…" />
          ) : (
            <button type="button" className="btn" onClick={() => setTarget(now)}>
              Trocar repositório…
            </button>
          )}
        </div>
      ) : (
        <form
          className="env-form hub-card-form"
          aria-label={`Trocar o repositório de ${pr.name}`}
          onSubmit={(e) => {
            e.preventDefault();
            rename();
          }}
        >
          <div className="field">
            <label htmlFor={`${id}-to`}>Repositório novo</label>
            <input
              id={`${id}-to`}
              className="mono"
              value={target}
              placeholder="owner/repo"
              aria-describedby={`${id}-help`}
              onChange={(e) => setTarget(e.target.value)}
            />
          </div>
          <p id={`${id}-help`} className="muted">
            Renomeie ou transfira no GitHub antes. O hub confere que {key} redireciona para o repositório novo e recusa a
            troca com sessão viva ou execução de épico em andamento.
          </p>
          <div className="form-actions">
            <button type="button" className="btn" onClick={() => setTarget(null)}>
              Cancelar
            </button>
            <button type="submit" className="btn btn-primary" disabled={settings.busy || !target.trim()}>
              {settings.busy ? "Trocando…" : "Trocar repositório"}
            </button>
          </div>
        </form>
      )}
    </section>
  );
}
