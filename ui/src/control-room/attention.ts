// Faixa "Precisa de você" (spec §10): só o que exige o humano. Função pura,
// testada à parte; vazia = tudo andando.
import type { EnvStatus, EnvView } from "../api/types";
import type { Dashboard, DashboardWorkItem, EnvInfo, GestorScope, PermissionRequest, Project, Session } from "../protocol/gen";
import { scopeText } from "../project/templates";
import type { ControlRoomProject, DigestProject, HubUpdateStatus, Warning } from "../protocol/hub-gen";
import { isBackupWarning, type MaintenanceSection } from "../maintenance/sections";
import { askKey, type Alert, type Ask } from "../state/tower";
import { duration } from "../util/time";
import { isEnvSyncedProject, itemShort, trackerLabel, itemRef, itemTitle, noIssue } from "../util/item";
import { permissionText } from "../terminal/permission";
import { rcOn, rcUrl } from "../terminal/remote";
import { DOCS_HELP_URL } from "../project/docs";
import { SYNC_FAIL_ALERT, syncFailures } from "../project/sync-health";
import type { DiscardTarget } from "../recovery/discard";

/** Intervalo padrão do sync com o GitHub (`gh_sync_interval_secs` = 180). */
export const SYNC_INTERVAL_MS = 180_000;
/** Intervalo padrão do sync com o Jira (`jira_sync_interval_secs` = 300, spec §6.5). */
export const JIRA_SYNC_INTERVAL_MS = 300_000;
/** Sync atrasado: último sucesso há mais de 3 intervalos. */
export const SYNC_LATE_FACTOR = 3;
export const FAILED_WINDOW_MS = 24 * 3_600_000;

export type AttentionKind =
  | "waiting"
  | "failed"
  | "interrupted"
  | "ci_failed"
  | "pilot_blocked"
  | "epic_stuck"
  | "env_down"
  | "docs"
  | "hub"
  | "alert"
  | "sync_failing"
  | "sync_late";

export type AttentionAction =
  | { to: "terminal"; env: string; session: string }
  | { to: "recovery"; env: string; session: string }
  | { to: "settings" }
  | { to: "hub" }
  | { to: "maintenance"; section: MaintenanceSection }
  | { to: "project"; env: string; projectId: number }
  /** A aba da execução de épico (#395). */
  | { to: "epic_run"; run: number; epic: number }
  /** Documentação no navegador (ex.: a seção "Docs dos projetos" de docs/hub.md). */
  | { to: "url"; url: string };

export interface AttentionItem {
  key: string;
  kind: AttentionKind;
  env: string;
  /** Rótulo do tipo, escrito (não só cor). */
  label: string;
  title: string;
  /**
   * Projeto do item, quando há um (sessão, sync, alerta de sessão): a coluna
   * própria na lista compacta (#357). Os itens do hub e dos ambientes não têm.
   */
  project?: string;
  /**
   * Repositório do projeto (`owner/repo`), quando há um: o card do projeto
   * (#358) conta por ele os itens que pedem você.
   */
  repo?: string;
  /** O título sem o projeto, para a lista compacta; ausente = `title`. */
  item?: string;
  detail: string;
  /** Desde quando (ms). */
  since: number;
  actionLabel: string;
  action: AttentionAction;
  /** Alerta de push pode ser dispensado. */
  alert?: Alert;
  /**
   * Web: link do Remote Control da sessão que espera você, quando ligado
   * (`claude.ai/code/<rc_session_id>`); o toque abre direto (spec do épico #205 §10.3).
   */
  remote?: string;
  /** Interrompida: "Descartar" ao lado de "Recuperar" (#138), sem passar pela retomada. */
  discard?: DiscardTarget;
}

/**
 * O que a Sala de controle lê do hub para os dois tipos de #360: os PRs/MRs
 * abertos por projeto (`hub.control_room.projects`, #354), as issues que o
 * piloto vem corrigindo (sessões vivas de `hub.autopilot.status`) e as
 * bloqueadas do resumo mais recente (`hub.autopilot.digest`, #184).
 */
export interface HubRoom {
  projects: ControlRoomProject[];
  /** Issues com sessão viva do piloto: o CI delas ainda está sendo corrigido. */
  pilotSessions: { owner: string; repo: string; gh_number: number }[];
  /** `blocked` dos projetos do resumo; `at` = quando o resumo saiu. */
  blocked: Pick<DigestProject, "owner" | "repo" | "name" | "blocked">[];
  blockedAt: number;
}

export interface AttentionInput {
  envs: EnvView[];
  status: Record<string, EnvStatus>;
  dashboards: Record<string, Dashboard>;
  alerts: Alert[];
  now: number;
  /**
   * Conexão com o hub (só se configurada), os avisos de `hub.status` e a
   * atualização do hub (`hub.update.get`, #421).
   */
  hub?: { status: EnvStatus | null; warnings: Warning[]; update?: HubUpdateStatus | null };
  /** `env.info` de cada ambiente (aviso `docs_unreachable`, #441/#444). */
  infos?: Record<string, EnvInfo>;
  /** Texto do pedido de cada sessão (push `needs_human`), se recebido. */
  asks?: Record<string, Ask>;
  /** Pedidos de permissão pendentes por ambiente (`session.permission.watch`). */
  permissions?: Record<string, PermissionRequest[]>;
  /**
   * Modo web (#201): o estado do ambiente é o do último envio ao hub, e
   * Configurações e Manutenção não existem; os avisos levam ao Hub e o
   * pedido pendente, ao painel da sessão (Remote Control).
   */
  web?: boolean;
  /** Leitura do hub (#360); sem hub, não há `room` e os dois tipos não aparecem. */
  room?: HubRoom;
}

/** Texto padrão do pedido pendente, sem a mensagem do agente. */
export const ASK_FALLBACK = "Permissão ou pergunta pendente no terminal";

const ORDER: AttentionKind[] = [
  "waiting",
  "failed",
  "interrupted",
  "ci_failed",
  "pilot_blocked",
  "epic_stuck",
  "env_down",
  "docs",
  "hub",
  "alert",
  "sync_failing",
  "sync_late",
];

/** Título de cada aviso de `hub.status` (`kind` estável do `cthubd`). */
export const HUB_WARNING_TITLE: Record<string, string> = {
  backup_disabled: "Snapshots do hub desligados",
  backup_same_device: "Backup no mesmo disco do hub",
  backup_failed: "Snapshot do hub falhou",
  backup_stale: "Snapshot do hub atrasado",
  backup_remote_failed: "Envio do backup para o destino remoto falhando",
  backup_remote_credentials: "Credencial do backup remoto inválida ou expirada",
  backup_remote_stale: "Backup remoto atrasado",
  backup_remote_unencrypted: "Backup remoto sem cifra",
  docs_backup_failed: "Backup dos docs falhou",
  docs_backup_stale: "Backup dos docs atrasado",
  docs_backup_too_large: "Docs acima do limite do backup",
  push_quarantine: "Linhas em quarentena no hub",
  repo_moved: "Repositório mudou de nome ou de dono no GitHub",
  recovery_not_configured: "Chave de recuperação não configurada",
  recovery_reverify_due: "Verificar a chave de recuperação",
  secrets_snapshot_stale: "Snapshot dos secrets desatualizado",
  secrets_snapshot_unreachable: "Destino dos snapshots de secrets inacessível",
  secrets_snapshot_same_device: "Snapshots de secrets no mesmo disco do hub",
  secrets_rotate_pending: "Secrets a rotacionar na origem",
};

const ALERT_TEXT: Record<string, string> = {
  transcript_volatile: "Transcript em local volátil: pode se perder se o ambiente cair",
  trust_failed: "Não foi possível pré-aceitar a confiança do Claude Code no worktree",
  secrets_stale: "Sessão iniciada com secrets de uma configuração desatualizada",
  secrets_unavailable: "Sessão iniciada sem secrets: cache do ambiente ilegível",
  docs_unreachable: "Sessão iniciada sem a pasta de docs: docs_root inacessível",
  epic_unresolved: "Sessão iniciada sem saber o épico da issue: as regras do épico podem estar faltando",
};

/** Rótulo das sessões do gestor de projetos (sem projeto nem issue). */
export const GESTOR_LABEL = "Gestor de projetos";

/** "Gestor de projetos · <escopo>": distingue as sessões do gestor vivas ao mesmo tempo. */
export function gestorLabel(scope?: GestorScope): string {
  return scope ? `${GESTOR_LABEL} · ${scopeText(scope)}` : GESTOR_LABEL;
}

/**
 * Work item e projeto de uma sessão, procurados no dashboard. `gestor` =
 * sessão do gestor de projetos (o sentinela fica fora de `projects`), com
 * o escopo dela em `scope`, se o ambiente o informou.
 */
export function lookup(
  d: Dashboard | undefined,
  s: Session,
): { wi?: DashboardWorkItem; project?: Project; gestor?: boolean; scope?: GestorScope } {
  if (d && d.gestor_work_item_id !== null && s.work_item_id === d.gestor_work_item_id) {
    // `?.`: ambiente anterior ao campo não manda `gestor_scopes`.
    return { gestor: true, scope: d.gestor_scopes?.[s.id] };
  }
  for (const p of d?.projects ?? []) {
    const wi = p.work_items.find((w) => w.id === s.work_item_id);
    if (wi) return { wi, project: p.project };
  }
  return {};
}

/** "control-tower #31 Título" ou "app PROJ-31 Título" (ou só a referência, sem título no cache). */
export function itemLabel(project?: Project, wi?: DashboardWorkItem, gestor = false, scope?: GestorScope): string {
  if (gestor) return gestorLabel(scope);
  if (!wi) return "sessão sem work item";
  if (noIssue(wi.gh_number)) return `${project ? project.name + " · " : ""}${itemRef(wi.gh_number)}`;
  const t = wi.title ? ` ${wi.title}` : "";
  return `${project ? project.name + " " : ""}${itemShort(project, wi.gh_number)}${t}`;
}

/** O item de uma sessão sem o projeto: "#31 Título", "Sessão do projeto" ou o gestor. */
export function sessionItem(project?: Project, wi?: DashboardWorkItem, gestor = false, scope?: GestorScope): string {
  if (gestor) return gestorLabel(scope);
  if (!wi) return "sessão sem work item";
  return itemTitle(wi, project);
}

/** `owner/repo` do projeto, a chave do card (#358). */
export const repoOf = (p: Pick<Project, "gh_owner" | "gh_repo">) => `${p.gh_owner}/${p.gh_repo}`;

/** Projeto e item de uma sessão, para a lista compacta (#357). */
function sessionWhere(project?: Project, wi?: DashboardWorkItem, gestor = false, scope?: GestorScope) {
  return { ...(project ? { project: project.name, repo: repoOf(project) } : {}), item: sessionItem(project, wi, gestor, scope) };
}

/** Issue no hub de uma sessão (`owner`/`repo`/número); `null` no gestor e no planejamento do projeto. */
export function issueRef(
  project?: Pick<Project, "gh_owner" | "gh_repo">,
  wi?: Pick<DashboardWorkItem, "gh_number">,
  gestor = false,
): { owner: string; repo: string; number: number } | null {
  return !gestor && wi && project && !noIssue(wi.gh_number)
    ? { owner: project.gh_owner, repo: project.gh_repo, number: wi.gh_number }
    : null;
}

const issueUrl = (p: ControlRoomProject | undefined, owner: string, repo: string, n: number) =>
  p?.tracker === "github" && p.forge === "github" ? `https://github.com/${owner}/${repo}/issues/${n}` : null;

/** Check vermelho e bloqueada pelo piloto (#360). */
function hubRoomItems(room: HubRoom, dashboards: Record<string, Dashboard>): AttentionItem[] {
  const out: AttentionItem[] = [];
  const piloting = (owner: string, repo: string, n: number) =>
    room.pilotSessions.some((s) => s.owner === owner && s.repo === repo && s.gh_number === n);
  for (const p of room.projects) {
    for (const pr of p.prs) {
      if (pr.checks.state !== "failure") continue;
      // O piloto ainda corrige: só pede a pessoa quando bloquear a issue.
      if (piloting(p.owner, p.repo, pr.issue)) continue;
      const names = pr.checks.failed_names.join(", ");
      out.push({
        key: `ci:${p.project_id}:${pr.number}`,
        kind: "ci_failed",
        env: "hub",
        label: "Check vermelho",
        title: `${p.name} #${pr.number}${pr.title ? ` ${pr.title}` : ""}`,
        project: p.name,
        repo: `${p.owner}/${p.repo}`,
        item: `#${pr.number}${pr.title ? ` ${pr.title}` : ""}`,
        detail: `${names || pr.checks.text || "Check"} falhou no último push`,
        // O espelho não guarda desde quando o check está vermelho: vale a leitura que o mudou.
        since: pr.checks.synced_at ?? pr.updated_at,
        actionLabel: "Abrir o check",
        action: { to: "url", url: pr.url },
      });
    }
  }
  // Motor travado (#395): o ciclo da execução falha a cada rodada.
  for (const p of room.projects) {
    for (const r of p.epic_runs) {
      if (r.stop?.kind !== "motor_travado") continue;
      const epic = `${r.epic_ref}${r.title ? ` ${r.title}` : ""}`;
      out.push({
        key: `epic-stuck:${r.run_id}`,
        kind: "epic_stuck",
        env: "hub",
        label: "Épico travado",
        title: `${p.name} ${epic}`,
        project: p.name,
        repo: `${p.owner}/${p.repo}`,
        item: epic,
        detail: `O motor não consegue avançar: ${r.stop.reason ?? "erro sem mensagem"}`,
        since: r.stop.since ?? r.updated_at,
        actionLabel: "Abrir a execução",
        action: { to: "epic_run", run: r.run_id, epic: r.epic },
      });
    }
  }
  for (const b of room.blocked) {
    const proj = room.projects.find((p) => p.owner === b.owner && p.repo === b.repo);
    for (const i of b.blocked) {
      // O resumo é diário: o dashboard do ambiente diz se a issue já saiu de bloqueada.
      const wi = Object.values(dashboards)
        .flatMap((d) => d.projects)
        .find((x) => x.project.gh_owner === b.owner && x.project.gh_repo === b.repo)
        ?.work_items.find((w) => w.gh_number === i.number);
      if (wi && wi.status !== "bloqueado") continue;
      const url = issueUrl(proj, b.owner, b.repo, i.number);
      out.push({
        key: `blocked:${b.owner}/${b.repo}#${i.number}`,
        kind: "pilot_blocked",
        env: "hub",
        label: "Bloqueada pelo piloto",
        title: `${b.name} #${i.number}${i.title ? ` ${i.title}` : ""}`,
        project: b.name,
        repo: `${b.owner}/${b.repo}`,
        item: `#${i.number}${i.title ? ` ${i.title}` : ""}`,
        detail: i.reason ?? "Sem motivo registrado",
        since: room.blockedAt,
        actionLabel: url ? "Abrir a issue" : "Ver hub",
        action: url ? { to: "url", url } : { to: "hub" },
      });
    }
  }
  return out;
}

export function attention(input: AttentionInput): AttentionItem[] {
  const { envs, status, dashboards, alerts, now, hub, asks, permissions, web, infos, room } = input;
  const out: AttentionItem[] = [];

  if (hub?.status && !hub.status.connected) {
    out.push({
      key: "hub:down",
      kind: "hub",
      env: "hub",
      label: "Hub",
      title: "Hub indisponível",
      detail: `${hub.status.error ?? "Reconectando…"}. As sessões seguem nos ambientes com a última configuração.`,
      since: hub.status.since,
      actionLabel: "Ver hub",
      action: { to: "hub" },
    });
  }
  for (const [i, w] of (hub?.warnings ?? []).entries()) {
    // Backup e snapshots do hub se resolvem em Manutenção (#338); o resto, na tela do hub.
    const backup = isBackupWarning(w.kind);
    out.push({
      key: `hub:${w.kind}:${i}`,
      kind: "hub",
      env: "hub",
      label: "Hub",
      title: HUB_WARNING_TITLE[w.kind] ?? "Aviso do hub",
      detail: w.message,
      since: now,
      actionLabel: backup && !web ? "Configurar backup" : "Ver hub",
      action: backup && !web ? { to: "maintenance", section: "backup" } : { to: "hub" },
    });
  }

  // Hub atrás do `update_ref` (#421): atualiza-se em Manutenção (na web, só se vê).
  const next = hub?.status?.connected && hub.update?.available?.update_available ? hub.update.available : null;
  if (next) {
    const behind = next.behind ?? next.commits.length;
    out.push({
      key: "hub:update",
      kind: "hub",
      env: "hub",
      label: "Hub",
      title: "Atualização do hub disponível",
      detail:
        `${next.build.version} em ${next.ref}` +
        (behind > 0 ? ` · ${behind} commit(s) novo(s)` : "") +
        ". Atualize o hub antes dos ambientes.",
      since: next.checked_at,
      actionLabel: web ? "Ver hub" : "Atualizar o hub",
      action: web ? { to: "hub" } : { to: "maintenance", section: "hub-updates" },
    });
  }

  for (const env of envs) {
    const st = status[env.id];
    if (st && !st.connected) {
      out.push({
        key: `env:${env.id}`,
        kind: "env_down",
        env: env.id,
        label: "Ambiente",
        title: web ? `${env.name} sem envio ao hub` : `${env.name} desconectado`,
        detail: st.error ?? "Reconectando…",
        since: st.since,
        actionLabel: web ? "Ver hub" : "Configurações",
        action: web ? { to: "hub" } : { to: "settings" },
      });
    }
    // `docs_root` inacessível (#441): as sessões novas sobem sem a pasta de
    // docs. Resolve-se na montagem do compartilhamento (docs/hub.md).
    const docs = st?.connected ? infos?.[env.id]?.docs : undefined;
    if (docs?.warning === "docs_unreachable") {
      out.push({
        key: `docs:${env.id}`,
        kind: "docs",
        env: env.id,
        label: "Docs",
        title: `${env.name}: pasta de docs inacessível`,
        detail: `docs_root ${docs.root ?? ""} inacessível (montagem caída?): as sessões novas sobem sem a pasta de docs.`,
        since: st!.since,
        actionLabel: "Ver documentação",
        action: { to: "url", url: DOCS_HELP_URL },
      });
    }
    const d = dashboards[env.id];
    if (!d) continue;

    for (const s of d.live_sessions) {
      const { wi, project, gestor, scope } = lookup(d, s);
      // Pedido de permissão segurado pelo daemon: responde-se na faixa do terminal.
      const req = permissions?.[env.id]?.find((p) => p.session_id === s.id);
      if (!req && wi?.status !== "aguardando_voce") continue;
      out.push({
        key: `wait:${env.id}:${s.id}`,
        kind: "waiting",
        env: env.id,
        label: req ? "Permissão" : "Aguardando você",
        title: itemLabel(project, wi, gestor, scope),
        ...sessionWhere(project, wi, gestor, scope),
        detail: req ? permissionText(req) : asks?.[askKey(env.id, s.id)]?.message || ASK_FALLBACK,
        since: req?.created_at ?? s.last_event_at,
        // O pedido se responde no terminal (faixa logo abaixo do console);
        // na web, pelo Remote Control, a partir do painel da sessão.
        actionLabel: web ? (rcOn(s) ? "Abrir no Remote Control" : "Ver sessão") : "Responder",
        action: { to: "terminal", env: env.id, session: s.id },
        ...(web && rcOn(s) ? { remote: rcUrl(s.rc_session_id!) } : {}),
      });
    }

    for (const s of d.interrupted_sessions) {
      const { wi, project, gestor, scope } = lookup(d, s);
      const title = itemLabel(project, wi, gestor, scope);
      out.push({
        key: `int:${env.id}:${s.id}`,
        kind: "interrupted",
        env: env.id,
        label: "Interrompida",
        title,
        ...sessionWhere(project, wi, gestor, scope),
        detail:
          s.exit_code === null
            ? "A sessão parou no meio do trabalho"
            : `O agente saiu com código ${s.exit_code} no meio do trabalho`,
        since: s.last_event_at,
        actionLabel: "Recuperar",
        action: { to: "recovery", env: env.id, session: s.id },
        // Só com o ambiente no ar (na web, com o canal reverso): o archive vai a ele.
        discard: st?.connected ? { env: env.id, session: s.id, name: title, item: issueRef(project, wi, gestor) } : undefined,
      });
    }

    for (const s of d.failed_sessions) {
      const ended = s.ended_at ?? s.last_event_at;
      if (now - ended > FAILED_WINDOW_MS) continue;
      const { wi, project, gestor, scope } = lookup(d, s);
      out.push({
        key: `fail:${env.id}:${s.id}`,
        kind: "failed",
        env: env.id,
        label: "Saiu com erro",
        title: itemLabel(project, wi, gestor, scope),
        ...sessionWhere(project, wi, gestor, scope),
        detail: `Processo terminou com código ${s.exit_code}`,
        since: ended,
        actionLabel: "Ver projeto",
        action: { to: "project", env: env.id, projectId: project?.id ?? wi?.project_id ?? 0 },
      });
    }

    for (const sync of d.sync) {
      const ref = sync.last_ok_at ?? null;
      const project = d.projects.find((p) => p.project.id === sync.project_id)?.project;
      // Projeto fora da lista (desatribuído ou excluído): ninguém o sincroniza mais.
      if (!project) continue;
      // Falhas seguidas (#90): a partir de `SYNC_FAIL_ALERT` (uma queda de rede
      // passageira não avisa); some na primeira rodada bem-sucedida, que zera a
      // conta. Ambiente anterior ao campo cai no "Sync atrasado" abaixo.
      const failures = syncFailures(sync);
      if (failures >= SYNC_FAIL_ALERT) {
        out.push({
          key: `syncfail:${env.id}:${sync.project_id}`,
          kind: "sync_failing",
          env: env.id,
          label: "Sync falhando",
          title: `${project.name}: sync falhando há ${failures} ciclos`,
          project: project.name,
          repo: repoOf(project),
          item: `Sync falhando há ${failures} ciclos`,
          detail:
            sync.last_error ??
            `${trackerLabel(project)} sem sincronizar${ref === null ? "" : `; último sucesso há ${duration(now - ref)}`}`,
          since: sync.failing_since ?? sync.last_attempt_at,
          actionLabel: "Ver projeto",
          action: { to: "project", env: env.id, projectId: sync.project_id },
        });
        continue;
      }
      // O ambiente lê Jira e GitLab no mesmo laço (`jira_sync_interval_secs`, #466).
      const interval = isEnvSyncedProject(project) ? JIRA_SYNC_INTERVAL_MS : SYNC_INTERVAL_MS;
      const late = ref === null ? sync.last_error !== null : now - ref > SYNC_LATE_FACTOR * interval;
      if (!late) continue;
      out.push({
        key: `sync:${env.id}:${sync.project_id}`,
        kind: "sync_late",
        env: env.id,
        label: "Sync atrasado",
        title: `${trackerLabel(project)} de ${project.name} sem sincronizar`,
        project: project.name,
        repo: repoOf(project),
        item: `${trackerLabel(project)} sem sincronizar`,
        detail:
          sync.last_error ??
          (ref === null ? "Ainda não sincronizou" : `Último sucesso há ${duration(now - ref)}`),
        since: ref ?? sync.last_attempt_at,
        actionLabel: "Ver projeto",
        action: { to: "project", env: env.id, projectId: sync.project_id },
      });
    }
  }

  if (hub && room) out.push(...hubRoomItems(room, dashboards));

  for (const a of alerts) {
    const d = dashboards[a.env];
    const live = d?.live_sessions.find((s) => s.id === a.session_id);
    const project = live ? lookup(d, live).project : undefined;
    out.push({
      key: `alert:${a.env}:${a.kind}:${a.session_id}:${a.at}`,
      kind: "alert",
      env: a.env,
      label: "Alerta",
      title: ALERT_TEXT[a.kind] ?? a.kind,
      ...(project ? { project: project.name, repo: repoOf(project) } : {}),
      detail: a.detail,
      since: a.at,
      actionLabel: live ? "Ver terminal" : "Configurações",
      action: live ? { to: "terminal", env: a.env, session: live.id } : { to: "settings" },
      alert: a,
    });
  }

  return out.sort(
    (a, b) => ORDER.indexOf(a.kind) - ORDER.indexOf(b.kind) || a.since - b.since,
  );
}
