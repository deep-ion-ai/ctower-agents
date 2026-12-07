// Seções do Hub (#313): endereço (aba própria por seção), grupos do painel
// lateral, contadores e o atalho de cada aviso de `hub.status` para a seção
// que o resolve. Funções puras, testadas em sections.test.ts.
import type { HubHealth, QuarantineGroup, Warning } from "../protocol/hub-gen";
import type { OpenTab, Screen } from "../state/nav";
import { plural } from "../shell/summary";
import { isBackupWarning, maintenanceTab } from "../maintenance/sections";
import { projectsPlace } from "../project/sections";

export type HubSection =
  | "overview"
  | "proposals"
  | "health"
  | "quarantine"
  /**
   * Antigo "Projetos e atribuições" (#314). Desde a #18 não é mais seção:
   * fica no tipo só como o nome de `hubTab("projects", ...)`, que abre o
   * projeto (Configurações) ou o índice de Projetos, e dos endereços
   * antigos, que o `screenTab` (state/nav.tsx) leva ao mesmo lugar.
   */
  | "projects"
  | "envs"
  /** A máquina do `cthubd` (#382): SO, CPU, memória e discos. */
  | "resources"
  /** Conexões com GitHub, GitLab e Jira (#238): cadastro, teste e remoção (desktop). */
  | "connections"
  | "secrets"
  | "recovery"
  /** Sessões web (#200, #201): listar e revogar. */
  | "web-sessions"
  /** Dispositivos da Web Push (#203): inscrever, eventos, testar e remover. */
  | "devices"
  /** Painel do piloto automático (#185): estado, fila, sessões e "pausar tudo". */
  | "autopilot-panel"
  /** Política de orçamento do piloto automático por conta (#180). */
  | "autopilot"
  /** Execução de épicos (#304): aprovação do plano, execução e integração. */
  | "epic-runs";

export const HUB_SECTION_LABEL: Record<HubSection, string> = {
  overview: "Visão geral",
  proposals: "Propostas do gestor",
  health: "Saúde dos projetos",
  quarantine: "Quarentena",
  projects: "Projetos e atribuições",
  connections: "Conexões",
  envs: "Ambientes",
  resources: "Recursos",
  secrets: "Secrets e variáveis",
  recovery: "Chave de recuperação",
  "web-sessions": "Sessões web",
  devices: "Dispositivos",
  "autopilot-panel": "Painel do piloto",
  autopilot: "Orçamento do plano",
  "epic-runs": "Execução de épicos",
};

/** Outros nomes pelos quais a paleta acha a seção. */
const KEYWORDS: Record<HubSection, string> = {
  overview: "avisos resumo início",
  proposals: "gestor aprovar rejeitar prioridade status ideias discussions",
  health: "sinais riscos parado bloqueado",
  quarantine: "push não cadastrado descartar",
  projects: "cadastro atribuições repositórios projetos índice",
  connections: "conexões github gitlab jira token credencial teste conta gh login",
  envs: "ambientes envio pendências limpezas",
  resources: "recursos máquina cthubd disco espaço memória ram cpu load uptime sistema",
  secrets: "variáveis env tokens chaves",
  recovery: "chave recuperação secrets verificar",
  "web-sessions": "navegador celular pwa cookie revogar sair acesso",
  devices: "notificações push celular pwa avisos alertas",
  "autopilot-panel": "piloto automático autônomo fila pausar retomar sessões estacionadas resumo manhã",
  autopilot: "piloto automático autônomo orçamento cota plano faixas horário semanal reserva",
  "epic-runs": "épico execução plano aprovar ondas sub-issues motor decisões integração merge",
};

export interface HubGroup {
  label: string;
  sections: HubSection[];
}

/** Grupos do painel lateral, na ordem. */
export const HUB_GROUPS: HubGroup[] = [
  { label: "Operação", sections: ["overview", "proposals", "health", "resources", "quarantine"] },
  // Projetos e atribuições saiu daqui na #18: cada projeto se configura na
  // aba Configurações dele, e o cadastro e a ordem ficam no índice de Projetos.
  { label: "Cadastro", sections: ["connections", "envs"] },
  // O token do GitHub do hub saiu da Segurança (#263): vem da conexão `github`, em Conexões (#275).
  { label: "Segurança", sections: ["secrets", "recovery"] },
  // Revogar só reduz acesso: fica no desktop e na web (spec §3.1).
  { label: "Acesso", sections: ["web-sessions", "devices"] },
  // Piloto automático (épico #178): o painel (#185, também na web) e a
  // política de orçamento por conta (#180, só no desktop).
  { label: "Piloto automático", sections: ["autopilot-panel", "autopilot"] },
  // Execução de épicos (#304, épico #295): também na web.
  { label: "Épicos", sections: ["epic-runs"] },
];

export const HUB_SECTIONS: HubSection[] = HUB_GROUPS.flatMap((g) => g.sections);

export function hubGroupOf(s: HubSection): string {
  // "projects" (#18) não tem grupo: era do Cadastro.
  return HUB_GROUPS.find((g) => g.sections.includes(s))?.label ?? "Cadastro";
}

// O pedido de cadastro mora com o formulário (#14); as abas do Hub o carregam.
export type { RegisterIntent } from "../project/NewProjectDialog";

/** Projeto pela chave natural (`hubTab("projects", { project })`: as Configurações dele, #18). */
export interface ProjectRef {
  owner: string;
  repo: string;
}

export type HubScreen = Extract<Screen, { name: "hub" }>;

/**
 * `id` da aba da seção. A Visão geral é a aba da própria tela (`hub`): a
 * barra de atividades e `go({ name: "hub" })` caem nela.
 */
export const hubTabId = (s: HubSection, run?: number): string =>
  s === "overview" ? "hub" : s === "epic-runs" && run !== undefined ? `hub:epic-runs:${run}` : `hub:${s}`;

/**
 * Aba da seção, para `useNav().openTab` (ex.: link "Hub › Secrets" das
 * Configurações). "projects" (#18) não é mais do Hub: o projeto, nas
 * Configurações (com `assign`, na seção Ambientes e atribuições com o
 * formulário aberto), ou, sem projeto, o índice de Projetos (com
 * `register`, o cadastro aberto). Sem `id`: o da aba do projeto ou do
 * índice (`mainTabId`).
 */
export function hubTab(s: HubSection, extra: Omit<HubScreen, "name" | "section"> = {}): OpenTab {
  if (s === "projects") return { screen: projectsPlace(extra) };
  return {
    id: hubTabId(s, extra.run),
    screen: s === "overview" ? { name: "hub", ...extra } : { name: "hub", section: s, ...extra },
  };
}

/**
 * Aba de uma execução de épico (#341): uma por execução, com o número do
 * épico no título, para acompanhar várias lado a lado.
 */
export function epicRunTab(run: { id: number; epic: number }): OpenTab {
  return { ...hubTab("epic-runs", { run: run.id }), title: `Épico #${run.epic}` };
}

/** Título da aba: "Hub · Propostas do gestor". */
export const hubTitle = (s: HubSection | undefined): string => `Hub · ${HUB_SECTION_LABEL[s ?? "overview"]}`;

/**
 * Lugares da paleta (#312): "Hub › Secrets e variáveis". Backup e
 * snapshots do hub ficam em Manutenção (#338).
 */
export const HUB_PLACES = HUB_SECTIONS.flatMap((s): HubSection[] => (s === "envs" ? ["projects", s] : [s])).map((s) => ({
  // "projects" (#18) segue na paleta, no lugar de antes (no Cadastro, antes
  // de Ambientes), como sinônimo do lugar antigo: quem procura "Hub
  // Projetos" ou "atribuições" (e os recentes gravados com o id
  // `hub:projects`) cai no índice de Projetos.
  id: `hub:${s}`,
  label: `Hub › ${HUB_SECTION_LABEL[s]}`,
  keywords: `hub ${KEYWORDS[s]}`,
  open: { tab: hubTab(s) },
}));

export interface WarningAction {
  /** Seção do Hub que resolve; `null` quando fica fora do Hub (backup: Manutenção, #338). */
  section: HubSection | null;
  /** Aba que o botão abre. */
  tab: OpenTab;
  /** Texto do botão que resolve. */
  label: string;
}

const inHub = (section: HubSection, label: string): WarningAction => ({ section, tab: hubTab(section), label });

/**
 * Onde se resolve um aviso de `hub.status` (pelo `kind`, estável): uma seção
 * do Hub ou, para backup e snapshots, Manutenção › Backup e snapshots.
 */
export function warningAction(kind: string, web = false): WarningAction | null {
  // Web: Manutenção e o grupo Segurança não existem (spec do épico #205 §10.2).
  if (web && (isBackupWarning(kind) || kind.startsWith("recovery_") || kind === "secrets_rotate_pending")) return null;
  if (isBackupWarning(kind)) return { section: null, tab: maintenanceTab("backup"), label: "Configurar backup" };
  if (kind.startsWith("recovery_")) return inHub("recovery", "Verificar chave");
  if (kind === "push_quarantine") return inHub("quarantine", "Revisar quarentena");
  if (kind === "secrets_rotate_pending") return inHub("secrets", "Revisar secrets");
  return null;
}

export interface SectionCount {
  /** Número, ou "!" quando a seção pede atenção sem contagem. */
  n: number | "!";
  /** Descrição acessível ("2 pendentes"). */
  text: string;
  tone?: "attention" | "error";
}

export interface HubCountsInput {
  warnings: Warning[];
  quarantine: QuarantineGroup[];
  /** Propostas pendentes e ideias a decidir. */
  pending: number;
  health: HubHealth | null;
  envs: number;
}

/** Projetos com linhas em quarentena (um aviso `push_quarantine` por projeto). */
export const quarantineProjects = (q: QuarantineGroup[]): number => new Set(q.map((g) => g.project_key)).size;

/** Sinais que pedem ação: os de aviso e os críticos (os informativos ficam só na seção). */
export const actionableSignals = (h: HubHealth | null) => (h?.signals ?? []).filter((s) => s.severity !== "info");

/**
 * Contadores do painel lateral: Visão geral = avisos de `hub.status`,
 * Propostas = pendentes (com as ideias a decidir), Saúde = sinais de aviso e críticos, Quarentena =
 * projetos com linhas; Ambientes = quantos há. As seções de
 * Segurança mostram "!" quando algum aviso é delas (os de backup contam só
 * na Visão geral: a seção fica em Manutenção).
 */
export function hubCounts(i: HubCountsInput): Partial<Record<HubSection, SectionCount>> {
  const out: Partial<Record<HubSection, SectionCount>> = {};
  if (i.warnings.length > 0) {
    out.overview = { n: i.warnings.length, text: plural(i.warnings.length, "aviso", "avisos"), tone: "attention" };
  }
  if (i.pending > 0) out.proposals = { n: i.pending, text: plural(i.pending, "pendente", "pendentes"), tone: "attention" };
  const signals = actionableSignals(i.health);
  if (signals.length > 0) {
    out.health = {
      n: signals.length,
      text: plural(signals.length, "sinal", "sinais"),
      tone: signals.some((s) => s.severity === "critico") ? "error" : undefined,
    };
  }
  const q = quarantineProjects(i.quarantine);
  if (q > 0) out.quarantine = { n: q, text: plural(q, "projeto", "projetos"), tone: "attention" };
  if (i.envs > 0) out.envs = { n: i.envs, text: plural(i.envs, "ambiente", "ambientes") };
  for (const w of i.warnings) {
    const a = warningAction(w.kind);
    if (a?.section && a.section !== "quarantine" && !out[a.section]) out[a.section] = { n: "!", text: "pede atenção", tone: "attention" };
  }
  return out;
}
