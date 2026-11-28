import { useId, useRef, useState } from "react";
import type { FeedbackSent, Session } from "../protocol/gen";
import type { HubCheckLog, HubHistory, HubPrFeedback, PrCheck } from "../protocol/hub-gen";
import { useStartSession } from "../shell/start";
import { useNav } from "../state/nav";
import { useTower } from "../state/tower";
import { changeRef, type ProviderProject } from "../util/item";
import { versionNewer } from "../util/version";
import { rcRequested } from "../web/envActions";
import { checkState, feedbackKey, GITLAB_LOG_PROTOCOL, useThreadPicks } from "./pr-feedback";
import {
  buildFeedback,
  byteLength,
  FEEDBACK_MAX_BYTES,
  FEEDBACK_PROTOCOL,
  liveTargets,
  logExcerpt,
  resumeTarget,
  sentText,
  targetKey,
  type FeedbackPrIn,
  type FeedbackTarget,
} from "./send-to-agent";

type Phase =
  | { state: "idle" }
  | { state: "composing" }
  | {
      state: "editing";
      text: string;
      original: string;
      sent: FeedbackSent;
      targets: FeedbackTarget[];
      target: string;
      sending: boolean;
      error: string | null;
    }
  | { state: "done"; message: string; open: { env: string; session: string } | null };

const LIVE_STATES = new Set(["starting", "running", "idle"]);

const kb = (n: number) => `${(n / 1024).toLocaleString("pt-BR", { maximumFractionDigits: 1 })} KB`;

/**
 * "Enviar ao agente" (#132, épico #136): um pedido único com os checks
 * falhos (nome e o fim do log, lido agora) e as threads marcadas na tela,
 * com o log e os comentários entre delimitadores de dados e a instrução
 * fixa. A pessoa revisa (e pode editar) o texto e escolhe o destino: a
 * sessão viva do item (`session.feedback`), a última sessão retomada com o
 * pedido (`session.resume`) ou uma sessão nova (a modal de início, com o
 * pedido no prompt). O ambiente grava o evento `pr_feedback_sent` no work
 * item, com o resumo e sem o texto.
 */
export function SendToAgent({
  owner,
  repo,
  number,
  project,
  data,
}: {
  owner: string;
  repo: string;
  number: number;
  project: ProviderProject;
  data: HubPrFeedback;
}) {
  const { api, hub, envs, infos, status, web } = useTower();
  const nav = useNav();
  const startSession = useStartSession();
  const picks = useThreadPicks(feedbackKey(owner, repo, number));
  const [phase, setPhase] = useState<Phase>({ state: "idle" });
  const button = useRef<HTMLButtonElement>(null);
  const id = useId();
  const github = (project.forge?.kind ?? "github") === "github";
  // O log do job do MR do GitLab vem pelo hub 1.31, do ambiente de sync (#134).
  const hubProtocol = hub.info?.protocol;
  const canLog = github || (!!hubProtocol && !versionNewer(GITLAB_LOG_PROTOCOL, hubProtocol));

  // O que vai, por PR aberto: os checks falhos do head atual (os de um push
  // anterior ainda não lido ficam de fora) e as threads marcadas.
  const openPrs = data.prs.filter((f) => f.pr.state === "open");
  const failedOf = (n: number): PrCheck[] => {
    const c = data.checks.find((x) => x.pr_number === n);
    const head = openPrs.find((f) => f.pr.number === n)?.pr.head_sha;
    if (!c || (head && head !== c.head_sha)) return [];
    return c.checks.filter((x) => checkState(x) === "failure");
  };
  const numbers = [...new Set([...openPrs.map((f) => f.pr.number), ...data.checks.map((c) => c.pr_number)])].sort(
    (a, b) => a - b,
  );
  const plan = numbers.map((n) => ({
    number: n,
    checks: failedOf(n),
    threads: (openPrs.find((f) => f.pr.number === n)?.threads ?? []).filter(picks.picked),
  }));
  const counts = { checks: plan.flatMap((p) => p.checks), threads: plan.flatMap((p) => p.threads) };
  const empty = counts.checks.length === 0 && counts.threads.length === 0;

  const envName = (env: string, daemon: string) =>
    envs.find((e) => e.id === env)?.name ?? hub.envs.find((h) => h.env_id === daemon)?.name ?? env;
  const lookup = { envByDaemon: hub.envByDaemon, envName };

  /** Por que não dá para mandar a esse destino agora; `null` = pode. */
  const blockedFor = (t: FeedbackTarget): string | null => {
    if (t.kind === "start") return null;
    if (status[t.env]?.connected === false) return `O ambiente ${t.envName} está desconectado.`;
    const p = infos[t.env]?.protocol;
    if (p && versionNewer(FEEDBACK_PROTOCOL, p)) {
      return `Atualize o ambiente ${t.envName} (protocolo ${p}; o envio ao agente pede ${FEEDBACK_PROTOCOL} ou maior).`;
    }
    return null;
  };

  /** O fim do log do job, cortado para o pedido; sem log (ou com erro), `null`. */
  const fetchLog = async (job: number): Promise<string | null> => {
    try {
      const l = await api.hubCall<HubCheckLog>("hub.workitem.check_log", { owner, repo, number, job_id: job });
      return l.text ? logExcerpt(l.text) || null : null;
    } catch {
      return null;
    }
  };

  const compose = async () => {
    setPhase({ state: "composing" });
    const prs: FeedbackPrIn[] = await Promise.all(
      plan.map(async (p) => ({
        number: p.number,
        threads: p.threads,
        checks: await Promise.all(
          p.checks.map(async (c) => ({
            name: c.name,
            url: c.url,
            log: canLog && c.job_id !== null ? await fetchLog(c.job_id) : null,
          })),
        ),
      })),
    );
    const { text, sent } = buildFeedback(prs, (n) => changeRef(project, n));
    // Destinos: as sessões vivas do item; sem elas, a última para retomar; e sempre uma nova.
    let targets: FeedbackTarget[] = [];
    try {
      const h = await api.hubCall<HubHistory>("hub.workitem.history", { owner, repo, number });
      const live = liveTargets(
        h.sessions.filter((s) => LIVE_STATES.has(s.state)),
        h.work_item.id,
        lookup,
      );
      const resume = live.length === 0 ? resumeTarget(h.sessions, lookup) : null;
      targets = [...live, ...(resume ? [resume] : [])];
    } catch {
      // Sem histórico no hub (item sem sessão): só a sessão nova.
    }
    targets.push({ kind: "start" });
    const first = targets.find((t) => !blockedFor(t)) ?? targets[targets.length - 1];
    setPhase({ state: "editing", text, original: text, sent, targets, target: targetKey(first), sending: false, error: null });
  };

  const send = async () => {
    if (phase.state !== "editing") return;
    const t = phase.targets.find((x) => targetKey(x) === phase.target);
    if (!t || blockedFor(t)) return;
    const sent: FeedbackSent = { ...phase.sent, edited: phase.text !== phase.original };
    const text = phase.text;
    setPhase({ ...phase, sending: true, error: null });
    try {
      if (t.kind === "live") {
        await api.call(t.env, "session.feedback", { session_id: t.session.id, text, sent });
        setPhase({
          state: "done",
          message: `Pedido enviado à sessão viva em ${t.envName}.`,
          open: { env: t.env, session: t.session.id },
        });
      } else if (t.kind === "resume") {
        const s = await api.call<Session>(t.env, "session.resume", {
          session_id: t.session.id,
          prompt: text,
          feedback: sent,
          // Pelo celular, a conversa segue pelo Remote Control.
          ...(web ? { remote_control: true } : {}),
        });
        if (web) rcRequested(s.id);
        setPhase({ state: "done", message: `Sessão retomada em ${t.envName} com o pedido.`, open: { env: t.env, session: s.id } });
        nav.openTerminal({ env: t.env, session: s.id });
      } else {
        startSession({ owner, repo, ghNumber: number, note: `\n\n${text}`, feedback: sent }, button.current);
        setPhase({
          state: "done",
          message: "O pedido foi para o prompt da modal de início: confira e inicie a sessão.",
          open: null,
        });
      }
    } catch (e) {
      setPhase({ ...phase, sending: false, error: e instanceof Error ? e.message : String(e) });
    }
  };

  const summary = sentText(counts);

  if (phase.state === "idle" || phase.state === "composing" || phase.state === "done") {
    return (
      <div className="pf-send" role="group" aria-label="Enviar ao agente">
        <div className="pf-row">
          <button
            ref={button}
            type="button"
            className="btn btn-sm"
            disabled={empty || phase.state === "composing"}
            aria-describedby={`${id}-what`}
            onClick={() => void compose()}
          >
            {phase.state === "composing" ? "Montando o pedido…" : "Enviar ao agente…"}
          </button>
          <span id={`${id}-what`} className="muted small">
            {empty ? "Nada a enviar: nenhum check falhou e nenhuma thread está marcada." : `Vai: ${summary}.`}
          </span>
        </div>
        {phase.state === "done" && (
          <p role="status" className="small">
            {phase.message}{" "}
            {phase.open && (
              <button
                type="button"
                className="linklike"
                onClick={() => phase.open && nav.openTerminal({ env: phase.open.env, session: phase.open.session })}
              >
                Abrir o terminal
              </button>
            )}
          </p>
        )}
      </div>
    );
  }

  const bytes = byteLength(phase.text);
  const tooBig = bytes > FEEDBACK_MAX_BYTES;
  const current = phase.targets.find((t) => targetKey(t) === phase.target);
  const blocked = current ? blockedFor(current) : "Escolha o destino.";
  const label = (t: FeedbackTarget) =>
    t.kind === "live"
      ? `Sessão viva em ${t.envName} (${t.session.tool})`
      : t.kind === "resume"
        ? `Retomar a última sessão, em ${t.envName} (${t.session.tool}, ${t.session.state === "interrupted" ? "interrompida" : "encerrada"})`
        : "Iniciar uma nova sessão (abre a modal de início com o pedido)";
  const noLive = !phase.targets.some((t) => t.kind === "live");

  return (
    <section className="pf-send pf-send-open" aria-label="Enviar ao agente">
      <p className="pf-sub">
        <strong>Enviar ao agente</strong> · {sentText(phase.sent)}
      </p>
      <label htmlFor={`${id}-text`} className="small">
        Pedido (revise ou edite antes de enviar; o log e os comentários vão como dados, entre delimitadores)
      </label>
      <textarea
        id={`${id}-text`}
        className="pf-send-text mono"
        value={phase.text}
        rows={14}
        spellCheck={false}
        onChange={(e) => setPhase({ ...phase, text: e.target.value })}
      />
      <p className={tooBig ? "start-error small" : "muted small"}>
        {kb(bytes)} de {kb(FEEDBACK_MAX_BYTES)}
        {tooBig && ": encurte o pedido (os trechos de log, por exemplo)"}
      </p>
      <fieldset className="pf-file">
        <legend>Para onde vai</legend>
        {noLive && <p className="muted small">O item não tem sessão viva.</p>}
        {phase.targets.map((t) => (
          <label key={targetKey(t)} className="pf-pick">
            <input
              type="radio"
              name={`${id}-target`}
              value={targetKey(t)}
              checked={phase.target === targetKey(t)}
              onChange={() => setPhase({ ...phase, target: targetKey(t) })}
            />
            <span className="small">{label(t)}</span>
          </label>
        ))}
      </fieldset>
      {blocked && (
        <p role="note" className="muted small">
          {blocked}
        </p>
      )}
      {phase.error && (
        <p role="alert" className="start-error small">
          Não foi possível enviar: {phase.error}
        </p>
      )}
      <div className="pf-row">
        <button
          type="button"
          className="btn btn-sm btn-primary"
          disabled={phase.sending || tooBig || !phase.text.trim() || !!blocked}
          onClick={() => void send()}
        >
          {phase.sending ? "Enviando…" : current?.kind === "start" ? "Continuar na modal" : "Enviar"}
        </button>
        <button type="button" className="btn btn-sm" disabled={phase.sending} onClick={() => setPhase({ state: "idle" })}>
          Cancelar
        </button>
      </div>
    </section>
  );
}
