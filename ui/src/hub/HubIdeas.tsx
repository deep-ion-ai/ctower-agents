// Ideias das Discussions (#128) em Hub › Propostas: as abertas da categoria
// "Ideias" de cada projeto GitHub, com os votos. Aprovar cria a issue, com o
// título e o corpo editáveis; rejeitar comenta o motivo e fecha a discussion.
import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { HubIdea, HubIdeas, HubIdeaText } from "../protocol/hub-gen";
import { useTower } from "../state/tower";
import { ago } from "../util/time";
import { versionNewer } from "../util/version";
import { errText } from "./calls";
import { Why } from "./HubProposals";

/** Protocolo do hub com `hub.ideas.*`. */
export const IDEAS_PROTOCOL = "1.38";

export interface IdeasData {
  /** O hub conhece as ideias. */
  on: boolean;
  /** Pendentes e incompletas: as que pedem ação. */
  todo: HubIdea[];
  past: HubIdea[];
  sources: HubIdeas["sources"];
  error: string | null;
  load(): Promise<void>;
}

export function useHubIdeas(): IdeasData {
  const { api, hub } = useTower();
  const protocol = hub.info?.protocol;
  const on = hub.connected && !!protocol && !versionNewer(IDEAS_PROTOCOL, protocol);
  const [data, setData] = useState<HubIdeas>({ ideas: [], sources: [] });
  const [error, setError] = useState<string | null>(null);
  const seq = useRef(0);

  const load = useCallback(async () => {
    const id = ++seq.current;
    try {
      const r = await api.hubCall<HubIdeas>("hub.ideas.list");
      if (id !== seq.current) return;
      setData(r);
      setError(null);
    } catch (e) {
      if (id === seq.current) setError(errText(e));
    }
  }, [api]);

  useEffect(() => {
    if (!on) return;
    void load();
    return api.onHubPush((e) => {
      if (e.event === "hub.proposals.changed") void load();
    });
  }, [api, on, load]);

  const open = (i: HubIdea) => i.state === "pendente" || i.incomplete;
  return {
    on,
    todo: on ? data.ideas.filter(open) : [],
    past: on ? data.ideas.filter((i) => !open(i)) : [],
    sources: on ? data.sources : [],
    error,
    load,
  };
}

const sameRepo = (a: { owner: string; repo: string }, b: { owner: string; repo: string }) =>
  a.owner === b.owner && a.repo === b.repo;

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

interface Draft {
  id: number;
  approve: boolean;
  title: string;
  body: string;
  note: string;
  label: string | null;
}

export function IdeasPanel({ now, data }: { now: number; data: IdeasData }) {
  const { api } = useTower();
  const ids = useId();
  const [draft, setDraft] = useState<Draft | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ text: string; error: boolean } | null>(null);
  const { todo, past, sources } = data;

  // A ideia saiu da lista (fechada no GitHub, decidida noutra janela).
  useEffect(() => {
    setDraft((d) => (d && !todo.some((i) => i.id === d.id) ? null : d));
  }, [todo]);

  if (!data.on) return null;

  const fail = (e: unknown) => setMsg({ text: errText(e), error: true });
  const open = (url: string) => void api.openUrl(url).catch(fail);

  const startApprove = async (i: HubIdea) => {
    setBusy(true);
    setMsg(null);
    try {
      const t = await api.hubCall<HubIdeaText>("hub.ideas.get", { id: i.id });
      setDraft({ id: i.id, approve: true, title: t.title, body: t.body, note: "", label: t.label });
    } catch (e) {
      fail(e);
    }
    setBusy(false);
  };

  const decide = async (id: number, approve: boolean, extra: object = {}) => {
    setBusy(true);
    setMsg(null);
    try {
      const r = await api.hubCall<HubIdea>("hub.ideas.decide", { id, approve, ...extra });
      const what = approve ? `Ideia aprovada: issue #${r.issue_number} criada` : "Ideia rejeitada";
      setMsg({ text: r.error ? `${what}, mas ${r.error}.` : `${what}.`, error: !!r.error });
      setDraft(null);
    } catch (e) {
      fail(e);
    }
    await data.load();
    setBusy(false);
  };

  const form = (d: Draft) => (
    <form
      aria-label={d.approve ? "Aprovar a ideia" : "Rejeitar a ideia"}
      className="idea-form"
      onSubmit={(e) => {
        e.preventDefault();
        void decide(d.id, d.approve, d.approve ? { title: d.title, body: d.body } : { note: d.note });
      }}
    >
      {d.approve ? (
        <>
          <div className="field">
            <label htmlFor={`${ids}-title`}>Título da issue</label>
            <input
              id={`${ids}-title`}
              type="text"
              maxLength={256}
              value={d.title}
              onChange={(e) => setDraft({ ...d, title: e.target.value })}
            />
          </div>
          <div className="field">
            <label htmlFor={`${ids}-body`}>Corpo da issue</label>
            <textarea
              id={`${ids}-body`}
              rows={12}
              value={d.body}
              onChange={(e) => setDraft({ ...d, body: e.target.value })}
            />
          </div>
          <p className="muted hint">
            O texto é de quem propôs e vai para o agente: revise antes de criar. A issue leva o link da discussion
            {d.label ? (
              <>
                {" "}
                e o rótulo <span className="mono">{d.label}</span>
              </>
            ) : (
              ", sem rótulo de aprovação (desligado no projeto)"
            )}
            .
          </p>
        </>
      ) : (
        <div className="field">
          <label htmlFor={`${ids}-note`}>Motivo (publicado na discussion, que será fechada)</label>
          <textarea
            id={`${ids}-note`}
            rows={4}
            value={d.note}
            onChange={(e) => setDraft({ ...d, note: e.target.value })}
          />
        </div>
      )}
      <div className="form-actions">
        <button
          type="submit"
          className={`btn ${d.approve ? "btn-primary" : "btn-danger"}`}
          disabled={busy || !(d.approve ? d.title.trim() && d.body.trim() : d.note.trim())}
        >
          {d.approve ? "Criar a issue" : "Comentar e fechar"}
        </button>
        <button type="button" className="btn" disabled={busy} onClick={() => setDraft(null)}>
          Cancelar
        </button>
      </div>
    </form>
  );

  return (
    <section aria-labelledby="hub-ideias" className="panel settings-section">
      <h2 id="hub-ideias">
        Ideias das Discussions{" "}
        {todo.length > 0 && (
          <span className="badge" data-tone="attention" aria-label={`${todo.length} ideia(s) a decidir`}>
            {todo.length}
          </span>
        )}
      </h2>
      {sources.map((s, n) => (
        <p key={`${s.owner}/${s.repo}`} id={`${ids}-src-${n}`} className="muted">
          <span className="mono">
            {s.owner}/{s.repo}
          </span>
          {s.blocked && <>: aprovar e rejeitar desabilitados, {s.blocked}. Depois de corrigir, sincronize o projeto.</>}
          {s.error && <>: ideias não lidas, {s.error}.</>}
        </p>
      ))}
      {todo.length === 0 ? (
        <p className="muted">Nenhuma ideia a decidir.</p>
      ) : (
        <ul className="hub-card-list" aria-label="Ideias a decidir">
          {todo.map((i) => {
            const src = sources.findIndex((s) => s.blocked && sameRepo(s, i));
            const off = {
              disabled: busy || src >= 0,
              title: src >= 0 ? (sources[src].blocked ?? undefined) : undefined,
              "aria-describedby": src >= 0 ? `${ids}-src-${src}` : undefined,
            };
            return (
              <li key={i.id} aria-label={`Ideia #${i.number}`} className="idea">
                <span className="badge">ideia</span>
                <div className="hub-card-text">
                  <button type="button" className="linklike" onClick={() => open(i.url)}>
                    {i.title}
                  </button>
                  <div className="hub-card-sub">
                    <strong>{plural(i.votes, "voto", "votos")}</strong> · {plural(i.comments, "comentário", "comentários")}{" "}
                    ·{" "}
                    <span className="mono">
                      {i.owner}/{i.repo}#{i.number}
                    </span>{" "}
                    · {i.author ?? "conta apagada"} · {ago(i.created_at, now)}
                  </div>
                  {i.incomplete ? (
                    <div className="start-error">
                      {i.state === "aprovada" ? `Aprovada (issue #${i.issue_number})` : "Rejeitada"}, incompleta
                      {i.error && `: ${i.error}`}
                    </div>
                  ) : (
                    <div className="hub-card-sub">
                      <Why text={i.excerpt} />
                    </div>
                  )}
                </div>
                {i.incomplete ? (
                  <button
                    type="button"
                    className="btn btn-sm"
                    {...off}
                    aria-label={`Completar a ideia #${i.number}`}
                    onClick={() => void decide(i.id, i.state === "aprovada")}
                  >
                    {i.state === "aprovada" ? "Comentar de novo" : "Fechar a discussion"}
                  </button>
                ) : (
                  <>
                    <button
                      type="button"
                      className="btn btn-sm"
                      {...off}
                      aria-label={`Rejeitar a ideia #${i.number}`}
                      onClick={() => {
                        setMsg(null);
                        setDraft({ id: i.id, approve: false, title: "", body: "", note: "", label: null });
                      }}
                    >
                      Rejeitar…
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm btn-primary"
                      {...off}
                      aria-label={`Aprovar a ideia #${i.number}`}
                      onClick={() => void startApprove(i)}
                    >
                      Aprovar…
                    </button>
                  </>
                )}
                {draft?.id === i.id && !i.incomplete && form(draft)}
              </li>
            );
          })}
        </ul>
      )}
      {(msg || data.error) && (
        <p role={msg && !msg.error ? "status" : "alert"} className={msg && !msg.error ? "state-on" : "start-error"}>
          {msg?.text ?? data.error}
        </p>
      )}
      {past.length > 0 && (
        <details className="proposals-past">
          <summary>Ideias decididas · {past.length}</summary>
          <ul className="hub-card-list" aria-label="Ideias decididas">
            {past.map((i) => (
              <li key={i.id}>
                <span className="hub-state" data-state={i.state}>
                  {i.state}
                </span>
                <div className="hub-card-text">
                  <button type="button" className="linklike" onClick={() => open(i.url)}>
                    {i.title}
                  </button>
                  {i.issue_url && (
                    <>
                      {" → "}
                      <button type="button" className="linklike mono" onClick={() => open(i.issue_url!)}>
                        #{i.issue_number}
                      </button>
                    </>
                  )}
                  <div className="hub-card-sub">
                    {[i.decision_note, i.error, i.decided_at !== null && ago(i.decided_at, now)]
                      .filter(Boolean)
                      .join(" · ")}
                  </div>
                </div>
              </li>
            ))}
          </ul>
        </details>
      )}
    </section>
  );
}
