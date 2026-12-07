import { useCallback, useEffect, useRef, useState } from "react";
import type { HubTree, HubTreeNode } from "../protocol/hub-gen";
import { useNav, type ItemIntent } from "../state/nav";
import { useTower } from "../state/tower";
import { Icon } from "../shell/icons";
import { useNow } from "../App";
import { hubClones, liveSessions } from "./clones";
import { ProjectTrail } from "./ProjectIndex";
import { ProjectView, useGoPage } from "./ProjectView";
import { ProjectOverview } from "./ProjectOverview";
import { autonomyOf, autonomyWarning } from "../hub/autonomy";
import { releaseOf } from "../hub/release";
import { useStartSession } from "../shell/start";
import {
  ProjectAutonomyCard,
  ProjectGestorCard, ProjectHealthCard, ProjectProposalsCard, ProjectReviewsCard, ProjectSyncCard } from "./OverviewCards";
import { projectSyncInfo, syncKey, useSyncRun } from "./sync-now";
import { ProjectSessions } from "./ProjectSessions";
import { ProjectSessionGrid } from "./ProjectSessionGrid";
import { ProjectDayEnd } from "./ProjectDayEnd";
import { ProjectSettings } from "./ProjectSettings";
import { projectsPlace, sectionOf, type ProjectPage, type ProjectSettingsSection } from "./sections";
import { projectSessions, sessionCounts } from "./sessions";
import { projectKey } from "./tabs";
import { cacheTree, cachedTree } from "./ui-store";
import { itemTitle, trackerLabel } from "../util/item";
import { assignmentText } from "../util/hub";
import { projectState, syncText, type Tone } from "./settings";
import type { AssignmentState } from "../protocol/hub-gen";
import type { Project } from "../protocol/gen";

const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();

/**
 * Tela Projeto pela visão do hub (spec do ledger centralizado §7): árvore,
 * status e resumo consolidados de todos os ambientes. Terminal e sessões
 * vivas continuam em cada daemon; a modal de início escolhe o ambiente (o
 * da atribuição) e manda `owner/repo` e o número.
 */
export function HubProjectScreen({
  owner,
  repo,
  item,
  view,
  section,
  assign,
}: {
  owner: string;
  repo: string;
  item?: ItemIntent;
  /** Aba do projeto (#17); sem ela, a Visão geral (#99). */
  view?: ProjectPage;
  /** Seção das Configurações. */
  section?: ProjectSettingsSection;
  /** Pedido de atribuição (#18): nas Configurações › Ambientes, abre o formulário. */
  assign?: true;
}) {
  const tower = useTower();
  const { api, hub, web, dashboards } = tower;
  const nav = useNav();
  const now = useNow();
  const addr = { name: "project" as const, owner, repo };
  const goPage = useGoPage(addr);
  const key = projectKey({ owner, repo });
  const [tree, setTree] = useState<HubTree | null>(() => cachedTree<HubTree>(key));
  const [error, setError] = useState<string | null>(null);

  // Só a resposta da última chamada vale: uma antiga (ou de outro projeto) é descartada.
  const seq = useRef(0);

  const load = useCallback(async () => {
    if (!hub.connected) return;
    const id = ++seq.current;
    try {
      const t = await api.hubCall<HubTree>("hub.tree.get", { owner, repo });
      if (id !== seq.current) return;
      cacheTree(projectKey({ owner, repo }), t);
      setTree(t);
      setError(null);
    } catch (e) {
      if (id === seq.current) setError(String(e));
    }
  }, [api, hub.connected, owner, repo]);

  const shownKey = useRef(key);
  useEffect(() => {
    if (shownKey.current === key) return;
    shownKey.current = key;
    seq.current++;
    setTree(cachedTree<HubTree>(key));
  }, [key]);

  // A visão do hub muda com os envios dos ambientes: recarrega junto, e
  // também assim que o "Sincronizar este projeto" termina (#422).
  const { done: synced } = useSyncRun(syncKey({ owner, repo }));
  useEffect(() => {
    void load();
  }, [hub.dashboard, load, synced]);

  const clones = hubClones(tower, owner, repo);
  /** Sessões vivas do item em cada ambiente conectado (para abrir o terminal). */
  const liveOf = (gh: number) =>
    liveSessions(clones, gh).map((l) => ({ env: l.env, name: l.name, session: l.session.id }));
  // A árvore de outro projeto (troca em andamento) não serve.
  const mine = tree && same(tree.project.gh_owner, owner) && same(tree.project.gh_repo, repo) ? tree : null;
  const p = mine?.project ?? null;
  // Pela chave do hub (`p`): o `owner` da rota pode diferir na caixa.
  const ref = { owner: p?.gh_owner ?? owner, repo: p?.gh_repo ?? repo };
  const hubProject = hub.projects.find((x) => same(x.project.gh_owner, owner) && same(x.project.gh_repo, repo)) ?? null;
  // Criar release (#204): com a release ligada no cadastro (só GitHub + GitHub).
  const startSession = useStartSession();
  const releaseOn = hubProject ? (releaseOf(hubProject.project)?.enabled ?? false) : false;

  // Sessões do projeto (#17): as dos ambientes conectados e as que o hub relata.
  const sessions = () =>
    projectSessions(
      clones,
      dashboards,
      hub.dashboard && hubProject
        ? { dashboard: hub.dashboard, envs: hub.envs, envByDaemon: hub.envByDaemon, projectId: hubProject.project.id }
        : null,
    );
  // Os projetos dos ambientes que são este do hub (mesmo repositório, sem distinguir a caixa).
  const only = (_e: string, x: Project) => same(x.gh_owner, ref.owner) && same(x.gh_repo, ref.repo);
  const TONE: Record<AssignmentState, Tone> = { applied: "ok", pending: "attention", error: "error" };
  // "Sincronizar este projeto" no cabeçalho e no cartão (#90); o projeto Jira
  // sincroniza só no ambiente de sync.
  const syncInfo = projectSyncInfo(tower, { owner: ref.owner, repo: ref.repo });

  return (
    <ProjectView<HubTreeNode>
      addr={addr}
      page={item ? "items" : view}
      pages={{
        overview: () => {
          const groups = sessions();
          const sync = syncText(hubProject?.sync ?? mine?.sync ?? null, now);
          const hp = hubProject?.project;
          return (
            <ProjectOverview
              state={hubProject ? projectState(hubProject, now) : null}
              sync={{ ...sync, error: hubProject?.sync?.last_error ?? null }}
              assignments={
                hubProject?.assignments.map((a) => ({ env: a.env_name, text: assignmentText(a), tone: TONE[a.state] })) ?? []
              }
              live={groups.flatMap((g) =>
                g.live.map((s) => {
                  const env = g.env;
                  return {
                    id: s.id,
                    label: itemTitle({ gh_number: s.gh, title: s.title }, p),
                    envName: g.name,
                    open: env ? () => nav.openTerminal({ env, session: s.id }) : undefined,
                  };
                }),
              )}
              counts={sessionCounts(groups)}
              onPage={goPage}
              extra={
                <>
                  {hp && (autonomyOf(hp)?.enabled || autonomyWarning(hp)) && (
                    <ProjectAutonomyCard
                      owner={ref.owner}
                      repo={ref.repo}
                      warning={autonomyWarning(hp)}
                      onSettings={() => goPage("settings", "autonomy")}
                    />
                  )}
                  <ProjectHealthCard owner={ref.owner} repo={ref.repo} project={hp ?? p} />
                  <ProjectSyncCard info={syncInfo} />
                  <ProjectGestorCard owner={ref.owner} repo={ref.repo} />
                  {/* Por projeto (`key`): trocar de projeto não mostra as propostas do anterior. */}
                  <ProjectProposalsCard key={key} owner={ref.owner} repo={ref.repo} />
                  <ProjectReviewsCard key={`rv:${key}`} clones={clones} />
                  <ProjectDayEnd now={now} only={only} />
                </>
              }
            />
          );
        },
        sessions: () => (
          <>
            <ProjectSessionGrid now={now} only={only} />
            <ProjectSessions
              groups={sessions()}
              project={p}
              now={now}
              emptyText="Nenhum ambiente com este projeto relatou sessões ao hub, e nenhum ambiente conectado o tem."
            />
          </>
        ),
        settings: () => (
          <ProjectSettings
            owner={ref.owner}
            repo={ref.repo}
            section={sectionOf({ name: "project", section }, web)}
            onSection={(s) => goPage("settings", s)}
            // A web é só leitura: o pedido de atribuição não abre nada lá.
            assign={!web && assign}
            // Atendido, o pedido sai do endereço (a aba fica em Ambientes): voltar a ela não reabre o formulário.
            onAssignHandled={() => goPage("settings", "envs")}
          />
        ),
      }}
      uiKey={key}
      name={p?.name ?? `${owner}/${repo}`}
      project={p}
      // "Só minhas" (#151): o "eu" do rastreador, do projeto no hub ou da árvore.
      me={hubProject?.sync?.me ?? mine?.sync?.me ?? null}
      roots={mine?.roots ?? null}
      syncedAt={mine?.sync?.last_ok_at ?? null}
      sync={syncInfo}
      syncAddr={{ owner: ref.owner, repo: ref.repo }}
      error={error}
      item={item}
      liveOf={liveOf}
      liveText={(n) => {
        const envs = n.summary.live_envs.length > 0 ? n.summary.live_envs : liveOf(n.issue.gh_number).map((l) => l.name);
        return envs.length > 0 ? envs.join(", ") : null;
      }}
      whereOf={(n) => n.summary.live_envs}
      // Web: só com um ambiente online (canal reverso) que tenha o projeto.
      canStart={clones.length > 0}
      startBase={{ owner, repo }}
      emptyText={`Nenhuma issue no espelho do ${trackerLabel(p)} do hub ainda.`}
      reviewOf={(gh) => {
        // Web: a Revisão da web é a lista, com "Marcar como revisadas" (WebReview).
        if (web) return null;
        for (const c of clones) {
          const wi = c.items.find((w) => w.gh_number === gh);
          if (wi) return { name: "review", env: c.env, workItemId: wi.id };
        }
        return null;
      }}
      onReload={load}
      docs={clones}
      headExtra={
        <>
          <span className="hub-badge" title="Visão consolidada de todos os ambientes">
            visão do hub
          </span>
          {/* Configurações do projeto (#8): desde a #17, a aba Configurações do
              próprio projeto, com os secrets e variáveis dele. Na web, só leitura. */}
          <button type="button" className="btn" onClick={() => goPage("settings")}>
            <Icon name="settings" size={14} /> Configurações do projeto
          </button>
          {releaseOn && (
            <button
              type="button"
              className="btn"
              disabled={clones.length === 0}
              title={
                clones.length === 0
                  ? "Nenhum ambiente conectado tem este projeto atribuído"
                  : "Mostra o estado da release e inicia a sessão de release (merges determinísticos pelo ctower release)"
              }
              onClick={(e) => startSession({ ...ref, release: true }, e.currentTarget)}
            >
              Criar release
            </button>
          )}
        </>
      }
      banner={
        clones.length === 0 &&
        mine && (
          <p className="banner" role="status">
            {web ? (
              "Nenhum ambiente com este projeto está online agora: dá para acompanhar, mas iniciar sessões volta quando um deles reconectar ao hub."
            ) : (
              // Só no desktop: na web a atribuição é só leitura.
              <>
                Nenhum ambiente conectado tem este projeto atribuído: dá para acompanhar, mas não iniciar sessões.{" "}
                <button
                  type="button"
                  className="btn btn-sm"
                  // Desde a #18, na seção Ambientes das Configurações do próprio projeto.
                  onClick={() => nav.go(projectsPlace({ project: ref, assign: true }))}
                >
                  Atribuir a um ambiente
                </button>
              </>
            )}
          </p>
        )
      }
      // Trilha "Projetos › X" (#16): trocar de projeto é pelo índice, e cada
      // projeto aberto fica na sua aba.
      picker={<ProjectTrail name={p?.name ?? `${owner}/${repo}`} title={`${ref.owner}/${ref.repo}`} />}
    />
  );
}
