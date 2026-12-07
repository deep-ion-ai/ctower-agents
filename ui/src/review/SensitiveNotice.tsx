import "./sensitive.css";
import type { SensitivePr } from "../protocol/hub-gen";
import { hasList, listKey, noteOpened, sensitiveOfIssue, useSensitivePrs } from "./sensitive";

/**
 * Aviso "Este PR altera: …" (#127), um por PR: recolhido, com a lista dos
 * arquivos sensíveis dentro. Abrir a lista libera o "Marcar como revisada".
 */
export function SensitiveNotice({ prs }: { prs: readonly SensitivePr[] }) {
  return prs.map((s) => {
    const key = `${s.owner}/${s.repo}#${s.pr_number}`;
    const pending = s.pending && (
      <p className="muted small sensitive-note">
        PR #{s.pr_number}: o sync ainda não leu os arquivos da última mudança; confira os caminhos sensíveis no PR.
      </p>
    );
    if (!hasList(s)) return <div key={key} className="sensitive-pending">{pending}</div>;
    const more = s.files.length - 1;
    return (
      <details
        // Lista nova (push): volta recolhida, para ser aberta de novo.
        key={listKey(s)}
        className="sensitive"
        aria-label={`Caminhos sensíveis do PR #${s.pr_number}`}
        onToggle={(e) => {
          if (e.currentTarget.open) noteOpened(s);
        }}
      >
        <summary>
          {prs.length > 1 ? `PR #${s.pr_number} altera: ` : "Este PR altera: "}
          {s.files.length > 0 ? <span className="mono">{s.files[0]}</span> : "arquivos demais para conferir"}
          {more > 0 && ` e mais ${more}`}
        </summary>
        {s.files.length > 0 && (
          <ul className="mono">
            {s.files.map((f) => (
              <li key={f}>{f}</li>
            ))}
          </ul>
        )}
        {s.truncated && (
          <p className="small sensitive-note">
            O GitHub não lista todos os arquivos deste PR: pode haver outros caminhos sensíveis. Confira no PR.
          </p>
        )}
        {pending}
      </details>
    );
  });
}

/** O aviso dos PRs abertos da issue, na tela dela. */
export function IssueSensitiveNotice({ owner, repo, number }: { owner: string; repo: string; number: number }) {
  const { list } = useSensitivePrs();
  return <SensitiveNotice prs={sensitiveOfIssue(list, owner, repo, number).filter((s) => s.open)} />;
}
