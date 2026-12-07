import { useState } from "react";
import { useTower } from "../../state/tower";
import type { HubProjectView } from "../../protocol/hub-gen";
import { SENSITIVE_PROTOCOL } from "../../review/sensitive";
import { DesktopOnly } from "../../web/DesktopOnly";
import type { SettingsRun } from "./run";

/**
 * Caminhos sensíveis do projeto (#127), na seção Geral, só GitHub + GitHub:
 * o PR que altera algum ganha o aviso na revisão. Lista vazia = desligado,
 * sem chamada extra ao GitHub. Hub anterior à 1.37: só o aviso.
 */
export function SensitivePathsCard({
  project: p,
  settings,
  readOnly = false,
}: {
  project: HubProjectView;
  settings: SettingsRun;
  /** Web (épico #205): só o resumo. */
  readOnly?: boolean;
}) {
  const { api } = useTower();
  const pr = p.project;
  // Ausente num hub anterior.
  const paths = pr.sensitive_paths as string[] | undefined;
  const [text, setText] = useState<string | null>(null);
  const id = `pc-sens-${pr.id}`;

  const save = async () => {
    if (text === null) return;
    const next = text
      .split("\n")
      .map((l) => l.trim())
      .filter(Boolean);
    const ok = await settings.run(async () => {
      await api.hubCall("hub.projects.update", { owner: pr.gh_owner, repo: pr.gh_repo, sensitive_paths: next });
      return next.length === 0
        ? `Aviso de caminhos sensíveis de ${pr.gh_owner}/${pr.gh_repo} desligado.`
        : `Caminhos sensíveis de ${pr.gh_owner}/${pr.gh_repo} salvos.`;
    });
    if (ok) setText(null);
  };

  return (
    <section className="hub-card" aria-labelledby={id}>
      <div className="hub-card-head">
        <h3 id={id}>Caminhos sensíveis</h3>
        {paths && !readOnly && text === null && (
          <button type="button" className="btn btn-sm" onClick={() => setText(paths.join("\n"))}>
            Alterar caminhos
          </button>
        )}
        {paths && readOnly && <DesktopOnly className="btn btn-sm" labels="Alterar caminhos" />}
      </div>
      <p className="muted hub-card-sub">
        O PR que altera algum destes caminhos mostra um aviso na revisão e só é marcado como revisado depois de aberta a
        lista.
      </p>
      {!paths ? (
        <p className="muted hub-card-empty" role="note">
          Este hub não tem o aviso de caminhos sensíveis (anterior ao protocolo {SENSITIVE_PROTOCOL}): atualize o hub.
        </p>
      ) : text !== null ? (
        <form
          className="env-form hub-card-form"
          aria-label={`Caminhos sensíveis de ${pr.name}`}
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <div className="field hub-wide">
            <label htmlFor={`${id}-t`}>Um caminho por linha</label>
            <textarea
              id={`${id}-t`}
              className="mono"
              rows={10}
              placeholder=".github/workflows/"
              value={text}
              aria-describedby={`${id}-h`}
              onChange={(e) => setText(e.target.value)}
            />
            <span id={`${id}-h`} className="hint muted">
              Arquivo ou pasta, a partir da raiz do repositório, sem curinga. Vazio desliga o aviso.
            </span>
          </div>
          <div className="form-actions">
            <button type="button" className="btn" onClick={() => setText(null)}>
              Cancelar
            </button>
            <button type="submit" className="btn btn-primary" disabled={settings.busy}>
              {settings.busy ? "Salvando…" : "Salvar caminhos"}
            </button>
          </div>
        </form>
      ) : paths.length === 0 ? (
        <p className="muted hub-card-empty">Nenhum: aviso desligado.</p>
      ) : (
        <ul className="hub-card-list mono" aria-label="Caminhos sensíveis do projeto">
          {paths.map((x) => (
            <li key={x}>{x}</li>
          ))}
        </ul>
      )}
    </section>
  );
}
