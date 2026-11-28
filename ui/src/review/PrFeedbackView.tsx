import "./pr-feedback.css";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import type { HubCheckLog, HubPrFeedback, PrCheck, PrChecks, PrFeedback } from "../protocol/hub-gen";
import { useTower } from "../state/tower";
import { changeLabel, changeRef, forgeLabel, type ProviderProject } from "../util/item";
import { versionNewer } from "../util/version";
import {
  CHECK_TEXT,
  CHECK_TONE,
  checkState,
  checksText,
  feedbackKey,
  GITLAB_LOG_PROTOCOL,
  groupThreads,
  PR_FEEDBACK_PROTOCOL,
  sortChecks,
  useThreadPicks,
} from "./pr-feedback";
import { SendToAgent } from "./SendToAgent";

/** Log de um job pedido nesta tela: só na memória do componente, nunca gravado. */
type LogView = { state: "loading" } | { state: "ok"; log: HubCheckLog } | { state: "error"; error: string };

/**
 * Checks e threads de review do PR do item (#131, épico #136), do espelho
 * do hub (`hub.workitem.pr_feedback`): por PR aberto, os checks do head com
 * a situação (o falho com "Ver log", que busca na hora o fim do log do job
 * pelo `hub.workitem.check_log` e o mostra sem gravar), e as threads não
 * resolvidas agrupadas por arquivo, cada uma com a caixa de seleção do envio
 * ao agente (as de autor externo começam desmarcadas), e no fim o "Enviar ao
 * agente" (#132) com os checks falhos e as threads marcadas. Também na web: sem o
 * hub capaz de buscar o log, "Ver log" vira o link da página do check.
 *
 * `refresh`: muda quando algo do item mudou (relê). `hideEmpty`: sem PR com
 * checks ou review (ou ainda lendo), não mostra nada (a tela da issue);
 * senão, uma linha. `title`: envolve tudo numa seção com esse título (que
 * também some quando não há nada a mostrar).
 */
export function PrFeedbackView({
  owner,
  repo,
  number,
  project,
  refresh = "",
  hideEmpty = false,
  className = "",
  headingLevel = 3,
  title,
  sectionClass = "",
}: {
  owner: string;
  repo: string;
  number: number;
  project: ProviderProject;
  refresh?: string;
  hideEmpty?: boolean;
  className?: string;
  headingLevel?: 3 | 4;
  title?: string;
  sectionClass?: string;
}) {
  // Com título, tudo numa seção; o que não aparece (null) leva a seção junto.
  const wrap = (x: ReactNode) =>
    title ? (
      <section className={sectionClass} aria-label={title}>
        <h3>{title}</h3>
        {x}
      </section>
    ) : (
      x
    );
  const { api, hub } = useTower();
  const protocol = hub.info?.protocol;
  const blocked = !hub.up
    ? "Checks e review vêm do hub, que está fora do ar."
    : protocol && versionNewer(PR_FEEDBACK_PROTOCOL, protocol)
      ? `Atualize o hub (protocolo ${protocol}; checks e review do ${changeLabel(project)} pedem ${PR_FEEDBACK_PROTOCOL} ou maior).`
      : null;
  const [data, setData] = useState<HubPrFeedback | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  const [logs, setLogs] = useState<Record<number, LogView>>({});
  const [shown, setShown] = useState<Record<number, boolean>>({});
  const seq = useRef(0);
  const key = feedbackKey(owner, repo, number);
  const picks = useThreadPicks(key);
  const noteId = useId();
  const H = headingLevel === 3 ? "h3" : "h4";
  const forge = forgeLabel(project);
  const github = (project.forge?.kind ?? "github") === "github";
  // O log do job do GitLab vem do ambiente de sync, pelo hub 1.31 (#134).
  const canLogForge = github || (!!protocol && !versionNewer(GITLAB_LOG_PROTOCOL, protocol));

  useEffect(() => {
    if (blocked) return;
    const id = ++seq.current;
    api.hubCall<HubPrFeedback>("hub.workitem.pr_feedback", { owner, repo, number }).then(
      (r) => {
        if (id !== seq.current) return;
        setData(r);
        setError(null);
      },
      (e) => {
        if (id === seq.current) setError(String(e));
      },
    );
  }, [api, blocked, owner, repo, number, refresh, tick]);

  const open = (url: string) => void api.openUrl(url).catch((e) => setError(String(e)));

  const toggleLog = (c: PrCheck) => {
    const job = c.job_id;
    if (job === null) return;
    const showing = !shown[job];
    setShown((s) => ({ ...s, [job]: showing }));
    // Já lido nesta tela (ou lendo): só mostra ou esconde. "Ler de novo" relê.
    if (!showing || (logs[job] && logs[job].state !== "error")) return;
    void fetchLog(job);
  };

  const fetchLog = async (job: number) => {
    setLogs((l) => ({ ...l, [job]: { state: "loading" } }));
    try {
      const log = await api.hubCall<HubCheckLog>("hub.workitem.check_log", { owner, repo, number, job_id: job });
      setLogs((l) => ({ ...l, [job]: { state: "ok", log } }));
    } catch (e) {
      setLogs((l) => ({ ...l, [job]: { state: "error", error: String(e) } }));
    }
  };

  if (blocked) {
    return hideEmpty ? null : wrap(<p className={`muted pf-msg ${className}`}>{blocked}</p>);
  }
  if (error && !data) {
    return wrap(
      <div className={`pf ${className}`}>
        <p role="alert" className="start-error pf-msg">
          Não foi possível ler checks e review: {error}
        </p>
        <button type="button" className="more" onClick={() => setTick((t) => t + 1)}>
          Tentar de novo
        </button>
      </div>,
    );
  }
  if (!data) {
    return hideEmpty
      ? null
      : wrap(
          <p className={`muted pf-msg ${className}`} role="status">
            Carregando checks e review…
          </p>,
        );
  }

  const openPrs = data.prs.filter((f) => f.pr.state === "open");
  const checksOf = (n: number) => data.checks.find((c) => c.pr_number === n);
  // PRs com algo a mostrar: os abertos do review e os que só têm checks.
  const numbers = [...new Set([...openPrs.map((f) => f.pr.number), ...data.checks.map((c) => c.pr_number)])].sort(
    (a, b) => b - a,
  );
  if (numbers.length === 0) {
    return hideEmpty
      ? null
      : wrap(<p className={`muted pf-msg ${className}`}>Sem {changeLabel(project)} aberto no espelho do hub.</p>);
  }
  const many = numbers.length > 1;

  const checkRow = (c: PrCheck, i: number) => {
    const st = checkState(c);
    const job = c.job_id;
    const canLog = canLogForge && job !== null;
    const log = job !== null ? logs[job] : undefined;
    const logId = `${noteId}-log-${job ?? i}`;
    return (
      <li key={`${c.name}-${job ?? i}`} className="pf-check" data-state={st}>
        <div className="pf-row">
          <span className="badge" data-tone={CHECK_TONE[st]}>
            {CHECK_TEXT[st]}
          </span>
          <span className="pf-name mono">{c.name}</span>
          {c.source === "status" && <span className="muted small">status</span>}
          <span className="pf-actions">
            {st === "failure" && canLog && (
              <button
                type="button"
                className="btn btn-sm"
                aria-expanded={!!shown[job]}
                aria-controls={logId}
                onClick={() => toggleLog(c)}
              >
                {shown[job] ? "Ocultar log" : "Ver log"}
              </button>
            )}
            {c.url && (
              <button
                type="button"
                className="btn btn-sm"
                title={`Abrir a página do check no ${forge}`}
                aria-label={`Abrir ${c.name} no ${forge}`}
                onClick={() => open(c.url!)}
              >
                {st === "failure" && !canLog ? `Ver no ${forge} ↗` : "↗"}
              </button>
            )}
          </span>
        </div>
        {job !== null && shown[job] && log && (
          <div id={logId} className="pf-log" aria-label={`Log de ${c.name}`} role="region">
            {log.state === "loading" ? (
              <p className="muted small" role="status">
                Buscando o fim do log no {forge}…
              </p>
            ) : log.state === "error" ? (
              <p role="alert" className="start-error small">
                Não foi possível ler o log: {log.error}{" "}
                <button type="button" className="linklike" onClick={() => void fetchLog(job)}>
                  Tentar de novo
                </button>
              </p>
            ) : log.log.text === null ? (
              <p className="muted small">
                O log não existe mais no {forge} ou o token do hub não tem acesso a ele.
              </p>
            ) : (
              <>
                <p className="muted small">
                  Últimas linhas do log, lidas agora (não ficam gravadas).{" "}
                  <button type="button" className="linklike" onClick={() => void fetchLog(job)}>
                    Ler de novo
                  </button>
                </p>
                <pre className="pf-pre mono" tabIndex={0}>
                  {log.log.text}
                </pre>
              </>
            )}
          </div>
        )}
      </li>
    );
  };

  const checksBlock = (n: number, c: PrChecks, f?: PrFeedback) => {
    // Checks de outro head: o push novo ainda não foi lido.
    const stale = !!f?.pr.head_sha && f.pr.head_sha !== c.head_sha;
    return (
      <div className="pf-block" aria-label={`Checks do ${changeRef(project, n)}`} role="group">
        <p className="pf-sub">
          <strong>Checks</strong> · {checksText(c)}
          {stale && <span className="muted"> · de um commit anterior (o push novo ainda não foi lido)</span>}
        </p>
        {c.checks.length > 0 && <ul className="pf-list">{sortChecks(c.checks).map(checkRow)}</ul>}
      </div>
    );
  };

  const reviewBlock = (f: PrFeedback) => {
    if (f.read_at_updated === null) {
      return <p className="muted small">Review ainda não lido pelo sync.</p>;
    }
    if (f.threads.length === 0 && f.changes_requested.length === 0) {
      return <p className="muted small">Nenhuma thread de review não resolvida.</p>;
    }
    return (
      <>
        {f.changes_requested.length > 0 && (
          <div className="pf-block" role="group" aria-label={`Pedidos de mudança do ${changeRef(project, f.pr.number)}`}>
            <p className="pf-sub">
              <strong>Pedem mudanças</strong> · {f.changes_requested.length}
            </p>
            <ul className="pf-list">
              {f.changes_requested.map((c) => (
                <li key={c.id} className="pf-thread">
                  <div className="pf-row">
                    <span className="pf-author">{c.author}</span>
                    {c.external && <ExternalBadge association={c.author_association} />}
                    <span className="pf-actions">
                      <button type="button" className="btn btn-sm" aria-label={`Abrir o review de ${c.author}`} onClick={() => open(c.url)}>
                        ↗
                      </button>
                    </span>
                  </div>
                  {c.body && <p className="pf-body">{c.body}</p>}
                </li>
              ))}
            </ul>
          </div>
        )}
        {f.threads.length > 0 && (
          <div className="pf-block" role="group" aria-label={`Threads não resolvidas do ${changeRef(project, f.pr.number)}`}>
            <p className="pf-sub" id={`${noteId}-threads-${f.pr.number}`}>
              <strong>Threads não resolvidas</strong> · {f.threads.length}
              <span className="muted"> · marcadas vão no envio ao agente; as de autor externo começam desmarcadas</span>
            </p>
            {groupThreads(f.threads).map((g) => (
              <fieldset key={g.path} className="pf-file">
                <legend className="mono">{g.path || `(comentários gerais do ${changeLabel(project)})`}</legend>
                <ul className="pf-list">
                  {g.threads.map((t) => {
                    // Discussão geral do MR (sem arquivo, #134): nem linha nem arquivo.
                    const where = t.line !== null ? `linha ${t.line}` : g.path ? "arquivo inteiro" : "geral";
                    return (
                      <li key={t.id} className="pf-thread" data-external={t.external || undefined}>
                        <div className="pf-row">
                          <label className="pf-pick">
                            <input
                              type="checkbox"
                              checked={picks.picked(t)}
                              onChange={(e) => picks.set(t.id, e.target.checked)}
                              aria-label={`Incluir no envio ao agente: ${g.path}, ${where}, de ${t.author}`}
                            />
                            <span className="mono small">{where}</span>
                          </label>
                          <span className="pf-author">{t.author}</span>
                          {t.external && <ExternalBadge association={t.author_association} />}
                          {t.outdated && <span className="muted small">trecho mudou</span>}
                          {t.replies > 0 && (
                            <span className="muted small">
                              {t.replies} {t.replies === 1 ? "resposta" : "respostas"}
                            </span>
                          )}
                          <span className="pf-actions">
                            <button
                              type="button"
                              className="btn btn-sm"
                              aria-label={`Abrir a thread de ${t.author} em ${g.path} no ${forge}`}
                              onClick={() => open(t.url)}
                            >
                              ↗
                            </button>
                          </span>
                        </div>
                        <p className="pf-body">{t.body}</p>
                      </li>
                    );
                  })}
                </ul>
              </fieldset>
            ))}
          </div>
        )}
      </>
    );
  };

  return wrap(
    <div className={`pf ${className}`}>
      {error && (
        <p role="alert" className="start-error small">
          {error}
        </p>
      )}
      {numbers.map((n) => {
        const f = openPrs.find((x) => x.pr.number === n);
        const c = checksOf(n);
        return (
          <section key={n} className="pf-pr" aria-label={`Checks e review do ${changeRef(project, n)}`}>
            {many && <H className="pf-pr-title">{changeRef(project, n)}</H>}
            {c ? checksBlock(n, c, f) : <p className="muted small">Checks ainda não lidos pelo sync do hub.</p>}
            {f ? reviewBlock(f) : null}
          </section>
        );
      })}
      {/* Um pedido só, com o que está marcado em todos os PRs abertos (#132). */}
      <SendToAgent owner={owner} repo={repo} number={number} project={project} data={data} />
    </div>,
  );
}

function ExternalBadge({ association }: { association: string }) {
  return (
    <span
      className="badge"
      data-tone="attention"
      title={`Autor de fora do projeto (${association || "sem associação"}): não entra no envio ao agente se você não marcar`}
    >
      externo
    </span>
  );
}
