//! Rastreador (onde estão as issues) e forja (onde está o repositório) de um
//! projeto, neutros de provedor (spec do Jira e GitLab §3, issue #347).
//!
//! No banco, cada um vira duas colunas: o tipo (`tracker_kind`,
//! `forge_kind`) e a configuração em JSON (`tracker_config`,
//! `forge_config`; `{}` no GitHub). No protocolo, o par vira um objeto
//! marcado por `kind` (`{ "kind": "github" }`, `{ "kind": "jira",
//! "project_key": ... }`). Endereço e credencial do Jira e do GitLab não
//! ficam aqui: vêm da conexão que o projeto referencia (#277,
//! [`crate::provider::ResolvedConnections`]).
//!
//! O work item guarda só o número (`gh_number`). No Jira, é o número da
//! chave (`PROJ-5450` → `5450`), e a chave em texto é sempre derivada do
//! projeto (`{project_key}-{n}`), nunca gravada. No GitLab, é o `iid` da
//! issue no projeto (`grupo/projeto#12` → `12`). As referências saem todas
//! de [`item_ref`], [`item_short`], [`item_key`] e [`item_url`].

use crate::provider::{ProviderKind, ResolvedConnections};
use crate::ParseEnumError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

str_enum!(TrackerKind, "tracker_kind", {
    Github => "github",
    Jira => "jira",
    Gitlab => "gitlab",
});
str_enum!(ForgeKind, "forge_kind", { Github => "github", Gitlab => "gitlab" });

impl TrackerKind {
    /// As issues do rastreador são lidas pelo ambiente de sync do projeto
    /// e sobem ao hub pelo espelho (`issue_mirror`, `tracker_status`): o
    /// Jira e o GitLab (épico #460). As do GitHub, o hub lê sozinho.
    pub fn synced_by_env(self) -> bool {
        matches!(self, TrackerKind::Jira | TrackerKind::Gitlab)
    }
}

// Papel de um tipo de issue do Jira no Control Tower (spec §6.3): `epic`
// vira épico, `bug` e `chore` valem como as labels do GitHub no prefixo da
// branch, e `ignore` tira a issue do espelho.
str_enum!(JiraTypeRole, "jira_type_role", {
    Epic => "epic",
    Issue => "issue",
    Bug => "bug",
    Chore => "chore",
    Ignore => "ignore",
});

// Papel de uma label do GitLab no Control Tower (épico #460): `bug` e
// `chore` valem como as labels do GitHub no prefixo da branch, e `ignore`
// tira a issue do espelho. O épico não entra aqui: é a `epic_label`.
str_enum!(GitlabLabelRole, "gitlab_label_role", {
    Bug => "bug",
    Chore => "chore",
    Ignore => "ignore",
});

// Estado de uma sprint do Jira Software: `active` (em andamento), `closed`
// (concluída) ou `future` (planejada).
str_enum!(SprintState, "sprint_state", {
    Active => "active",
    Closed => "closed",
    Future => "future",
});

/// Sprint do Jira Software em que uma issue está ou esteve. Uma issue pode
/// ter várias: as fechadas por onde passou e a atual (ativa ou futura).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Sprint {
    pub id: i64,
    pub name: String,
    pub state: SprintState,
    /// Quadro de origem (`rapidViewId`/`boardId`).
    #[serde(default)]
    pub board_id: Option<i64>,
    /// Início, fim previsto e conclusão (ms); `None` = não definido.
    #[serde(default)]
    pub start_date: Option<i64>,
    #[serde(default)]
    pub end_date: Option<i64>,
    #[serde(default)]
    pub complete_date: Option<i64>,
}

/// JQL do modo "somente a sprint ativa".
pub const ACTIVE_SPRINT_JQL: &str = "sprint in openSprints()";
/// Limite padrão de issues sincronizadas fora do modo sprint ativa.
pub const DEFAULT_MAX_ISSUES: u32 = 100;
/// Teto do limite de issues sincronizadas.
pub const MAX_ISSUES_CEILING: u32 = 5000;

fn default_max_issues() -> u32 {
    DEFAULT_MAX_ISSUES
}

/// `tracker_config` do projeto Jira.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct JiraConfig {
    /// Chave do projeto Jira (`PROJ`).
    pub project_key: String,
    /// Filtro JQL do sync (obrigatório sem `active_sprint_only`); ignorado
    /// com `active_sprint_only`.
    pub jql: String,
    /// Sincroniza só a sprint ativa (`sprint in openSprints()`), sem limite
    /// de quantidade. Ausente (cadastro anterior) = `false`: o sync usa o
    /// `jql` com o `max_issues`, e a próxima reconciliação poda o espelho
    /// para as `max_issues` mais recentes (mais as que têm work item).
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub active_sprint_only: bool,
    /// Fora do modo sprint ativa, quantas issues do `jql` ficam no espelho:
    /// as mais recentes por `updated` (mais as com work item e os pais
    /// delas). Ausente = 100. Ignorado com `active_sprint_only`.
    #[serde(default = "default_max_issues")]
    #[cfg_attr(feature = "ts", ts(as = "Option<u32>", optional))]
    pub max_issues: u32,
    /// Campo do Epic Link (`customfield_10601`).
    pub epic_link_field: String,
    /// Campo do Epic Name (`customfield_10604`).
    pub epic_name_field: String,
    /// Campo da sprint (`customfield_10600`); vazio = detectar em cada
    /// issue (o `customfield_*` com o formato de sprint do Jira Software).
    /// Opcional no TypeScript: o hub anterior não manda.
    #[cfg_attr(feature = "ts", ts(as = "Option<String>", optional))]
    pub sprint_field: String,
    /// Nome do tipo de issue → papel.
    pub type_map: BTreeMap<String, JiraTypeRole>,
    /// Campos próprios do projeto na tela da issue, depois dos 5 padrão e
    /// na ordem do cadastro. Ausente (cadastro anterior) = nenhum.
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<JiraExtraField>>", optional))]
    pub extra_fields: Vec<JiraExtraField>,
    /// Conexão do hub com o Jira (`tracker.connection`, #235). URL,
    /// credencial e `config_file` do jira-cli vêm dela
    /// ([`crate::provider::resolve_connections`]); o cadastro do projeto
    /// exige uma (#277).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number", optional))]
    pub connection: Option<i64>,
}

/// Teto de campos próprios no cadastro do projeto Jira.
pub const MAX_JIRA_EXTRA_FIELDS: usize = 20;

/// Campo próprio do projeto Jira mostrado na tela da issue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct JiraExtraField {
    /// ID do campo no Jira (`customfield_10099`).
    pub id: String,
    /// Rótulo na tela ("Responsável pela implementação").
    pub label: String,
}

impl Default for JiraConfig {
    fn default() -> Self {
        JiraConfig {
            project_key: String::new(),
            jql: String::new(),
            active_sprint_only: false,
            max_issues: DEFAULT_MAX_ISSUES,
            epic_link_field: String::new(),
            epic_name_field: String::new(),
            sprint_field: String::new(),
            type_map: BTreeMap::new(),
            extra_fields: Vec::new(),
            connection: None,
        }
    }
}

impl JiraConfig {
    /// O JQL que o sync usa: o da sprint ativa no modo sprint ativa, senão
    /// o `jql` do cadastro (vazio = o projeto todo, só em cadastro
    /// anterior).
    pub fn effective_jql(&self) -> String {
        if self.active_sprint_only {
            ACTIVE_SPRINT_JQL.to_string()
        } else {
            self.jql.trim().to_string()
        }
    }

    /// Quantas issues o sync espelha (as mais recentes); `None` = sem
    /// limite (modo sprint ativa).
    pub fn issue_limit(&self) -> Option<usize> {
        (!self.active_sprint_only).then(|| self.max_issues.clamp(1, MAX_ISSUES_CEILING) as usize)
    }

    /// Número da chave do projeto (`PROJ-5450` → `5450`); `None` se a
    /// chave é de outro projeto ou não tem número.
    pub fn number_from_key(&self, key: &str) -> Option<i64> {
        let n = key
            .strip_prefix(self.project_key.as_str())?
            .strip_prefix('-')?;
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        n.parse().ok().filter(|n| *n > 0)
    }

    fn key(&self, n: i64) -> String {
        format!("{}-{n}", self.project_key)
    }
}

/// Label de épico padrão do rastreador GitLab.
pub const DEFAULT_GITLAB_EPIC_LABEL: &str = "epic";

/// `tracker_config` do projeto GitLab (épico #460). O GitLab Free não tem
/// Epics: o épico é uma issue com a `epic_label`, e as sub-issues são os
/// itens filhos dela na hierarquia de work items. Host e credencial vêm da
/// conexão, a mesma da forja.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct GitlabTrackerConfig {
    /// Caminho do projeto das issues (`grupo/projeto/app`): o da forja (o
    /// cadastro preenche quando vem vazio e recusa outro).
    pub path: String,
    /// Label que marca a issue como épico. Ausente = `epic`.
    pub epic_label: String,
    /// Label → papel. Labels fora dele não mudam nada.
    pub label_map: BTreeMap<String, GitlabLabelRole>,
    /// Filtro do sync: só as issues com todas estas labels; vazio = todas.
    pub labels: Vec<String>,
    /// Filtro do sync: só as issues deste milestone (título); vazio =
    /// qualquer um.
    pub milestone: String,
    /// Quantas issues do filtro ficam no espelho: as mais recentes por
    /// `updated_at` (mais as com work item e os pais delas). Ausente = 100.
    #[serde(default = "default_max_issues")]
    #[cfg_attr(feature = "ts", ts(as = "Option<u32>", optional))]
    pub max_issues: u32,
    /// Conexão do hub com o GitLab (`tracker.connection`), a mesma da
    /// forja ([`crate::provider::share_connection`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number", optional))]
    pub connection: Option<i64>,
}

impl Default for GitlabTrackerConfig {
    fn default() -> Self {
        GitlabTrackerConfig {
            path: String::new(),
            epic_label: DEFAULT_GITLAB_EPIC_LABEL.to_string(),
            label_map: BTreeMap::new(),
            labels: Vec::new(),
            milestone: String::new(),
            max_issues: DEFAULT_MAX_ISSUES,
            connection: None,
        }
    }
}

impl GitlabTrackerConfig {
    /// Quantas issues o sync espelha (as mais recentes), entre 1 e o teto.
    pub fn issue_limit(&self) -> usize {
        self.max_issues.clamp(1, MAX_ISSUES_CEILING) as usize
    }

    /// Papel da label (sem diferenciar maiúsculas, como o GitLab).
    pub fn label_role(&self, label: &str) -> Option<GitlabLabelRole> {
        self.label_map
            .iter()
            .find(|(k, _)| same_label(k, label))
            .map(|(_, v)| *v)
    }

    /// A label é a de épico (sem diferenciar maiúsculas).
    pub fn is_epic_label(&self, label: &str) -> bool {
        same_label(&self.epic_label, label)
    }
}

/// Duas labels do GitLab são a mesma: iguais sem diferenciar maiúsculas
/// (inclusive as acentuadas), sem os espaços das pontas. Vazia nunca bate.
pub fn same_label(a: &str, b: &str) -> bool {
    same_identity(a, b)
}

/// Mapa de labels padrão do cadastro GitLab.
pub fn default_label_map() -> BTreeMap<String, GitlabLabelRole> {
    [("bug".to_string(), GitlabLabelRole::Bug)].into()
}

/// `forge_config` do projeto GitLab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct GitlabConfig {
    /// Caminho do projeto (`grupo/projeto/app`).
    pub path: String,
    /// URL de clone como o usuário colou (HTTPS ou SSH).
    pub clone_url: String,
    /// Conexão do hub com o GitLab (`forge.connection`, #235). Host e
    /// credencial vêm dela ([`crate::provider::resolve_connections`]); o
    /// cadastro do projeto exige uma (#277).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number", optional))]
    pub connection: Option<i64>,
}

/// `tracker_config` e `forge_config` do projeto GitHub (#275): só a conexão.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct GithubConfig {
    /// Conexão GitHub do hub (`tracker.connection`/`forge.connection`). O
    /// rastreador e a forja do projeto usam a mesma; sem ela, a conexão
    /// `github` padrão.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number", optional))]
    pub connection: Option<i64>,
}

/// Rastreador do projeto com a configuração dele.
// Um por projeto, lido raramente: não vale o `Box` no Jira.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrackerConfig {
    Github(GithubConfig),
    Jira(JiraConfig),
    Gitlab(GitlabTrackerConfig),
}

impl Default for TrackerConfig {
    fn default() -> Self {
        TrackerConfig::Github(GithubConfig::default())
    }
}

/// Forja do projeto com a configuração dela.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ForgeConfig {
    Github(GithubConfig),
    Gitlab(GitlabConfig),
}

impl Default for ForgeConfig {
    fn default() -> Self {
        ForgeConfig::Github(GithubConfig::default())
    }
}

/// Conexão GitHub do projeto (#275): a do rastreador ou, sem ela, a da
/// forja. `None` = o projeto não referencia conexão GitHub (vale a padrão,
/// `provider::github_connection`).
pub fn github_connection(tracker: &TrackerConfig, forge: &ForgeConfig) -> Option<i64> {
    crate::provider::project_ref(tracker, forge, ProviderKind::Github).flatten()
}

/// O tipo de conexão de mesmo nome no fio: todo tipo de rastreador e de
/// forja é um [`ProviderKind`] (o teste `tipos_do_projeto_sao_tipos_de_conexao`
/// confere).
fn provider_of(wire: &str) -> ProviderKind {
    wire.parse()
        .expect("tipo de rastreador e de forja é tipo de conexão")
}

impl From<TrackerKind> for ProviderKind {
    fn from(k: TrackerKind) -> Self {
        provider_of(k.as_str())
    }
}

impl From<ForgeKind> for ProviderKind {
    fn from(k: ForgeKind) -> Self {
        provider_of(k.as_str())
    }
}

/// Par de colunas (tipo, JSON) que não forma uma configuração válida.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("configuração inválida de {column}: {message}")]
pub struct ConfigColumnError {
    pub column: &'static str,
    pub message: String,
}

fn config_json<T: Serialize>(cfg: Option<&T>) -> String {
    cfg.map(|c| serde_json::to_string(c).expect("configuração serializa"))
        .unwrap_or_else(|| "{}".to_string())
}

/// Configuração GitHub da coluna (#275): só a conexão. Coluna ilegível
/// (anterior à conexão, `{}` ou outro texto) vale como sem conexão: o
/// projeto usa a conexão `github` padrão.
fn github_config(json: &str) -> GithubConfig {
    serde_json::from_str(json).unwrap_or_default()
}

fn parse_config<T: serde::de::DeserializeOwned>(
    column: &'static str,
    json: &str,
) -> Result<T, ConfigColumnError> {
    serde_json::from_str(json).map_err(|e| ConfigColumnError {
        column,
        message: e.to_string(),
    })
}

impl TrackerConfig {
    pub fn kind(&self) -> TrackerKind {
        match self {
            TrackerConfig::Github(_) => TrackerKind::Github,
            TrackerConfig::Jira(_) => TrackerKind::Jira,
            TrackerConfig::Gitlab(_) => TrackerKind::Gitlab,
        }
    }

    /// Tipo da conexão do rastreador ([`crate::provider::descriptor`]).
    pub fn provider(&self) -> ProviderKind {
        self.kind().into()
    }

    /// Conexão do hub que o rastreador referencia (`tracker.connection`).
    pub fn connection(&self) -> Option<i64> {
        match self {
            TrackerConfig::Github(c) => c.connection,
            TrackerConfig::Jira(c) => c.connection,
            TrackerConfig::Gitlab(c) => c.connection,
        }
    }

    pub fn connection_mut(&mut self) -> &mut Option<i64> {
        match self {
            TrackerConfig::Github(c) => &mut c.connection,
            TrackerConfig::Jira(c) => &mut c.connection,
            TrackerConfig::Gitlab(c) => &mut c.connection,
        }
    }

    pub fn jira(&self) -> Option<&JiraConfig> {
        match self {
            TrackerConfig::Jira(c) => Some(c),
            _ => None,
        }
    }

    pub fn github(&self) -> Option<&GithubConfig> {
        match self {
            TrackerConfig::Github(c) => Some(c),
            _ => None,
        }
    }

    pub fn gitlab(&self) -> Option<&GitlabTrackerConfig> {
        match self {
            TrackerConfig::Gitlab(c) => Some(c),
            _ => None,
        }
    }

    /// Valor da coluna `tracker_config` (`{}` no GitHub sem conexão).
    pub fn config_json(&self) -> String {
        match self {
            TrackerConfig::Github(g) => config_json(Some(g)),
            TrackerConfig::Jira(j) => config_json(Some(j)),
            TrackerConfig::Gitlab(g) => config_json(Some(g)),
        }
    }

    /// Monta a partir das colunas `tracker_kind` e `tracker_config`.
    pub fn from_columns(kind: &str, json: &str) -> Result<Self, ConfigColumnError> {
        let kind = kind.parse::<TrackerKind>().map_err(|e| ConfigColumnError {
            column: "tracker_kind",
            message: e.to_string(),
        })?;
        Ok(match kind {
            TrackerKind::Github => TrackerConfig::Github(github_config(json)),
            TrackerKind::Jira => TrackerConfig::Jira(parse_config("tracker_config", json)?),
            TrackerKind::Gitlab => TrackerConfig::Gitlab(parse_config("tracker_config", json)?),
        })
    }
}

impl ForgeConfig {
    pub fn kind(&self) -> ForgeKind {
        match self {
            ForgeConfig::Github(_) => ForgeKind::Github,
            ForgeConfig::Gitlab(_) => ForgeKind::Gitlab,
        }
    }

    /// Tipo da conexão da forja ([`crate::provider::descriptor`]).
    pub fn provider(&self) -> ProviderKind {
        self.kind().into()
    }

    /// Conexão do hub que a forja referencia (`forge.connection`).
    pub fn connection(&self) -> Option<i64> {
        match self {
            ForgeConfig::Github(c) => c.connection,
            ForgeConfig::Gitlab(c) => c.connection,
        }
    }

    pub fn connection_mut(&mut self) -> &mut Option<i64> {
        match self {
            ForgeConfig::Github(c) => &mut c.connection,
            ForgeConfig::Gitlab(c) => &mut c.connection,
        }
    }

    pub fn gitlab(&self) -> Option<&GitlabConfig> {
        match self {
            ForgeConfig::Gitlab(c) => Some(c),
            ForgeConfig::Github(_) => None,
        }
    }

    pub fn github(&self) -> Option<&GithubConfig> {
        match self {
            ForgeConfig::Github(c) => Some(c),
            ForgeConfig::Gitlab(_) => None,
        }
    }

    /// Valor da coluna `forge_config` (`{}` no GitHub sem conexão).
    pub fn config_json(&self) -> String {
        match self {
            ForgeConfig::Github(g) => config_json(Some(g)),
            ForgeConfig::Gitlab(g) => config_json(Some(g)),
        }
    }

    /// Monta a partir das colunas `forge_kind` e `forge_config`.
    pub fn from_columns(kind: &str, json: &str) -> Result<Self, ConfigColumnError> {
        let kind = kind.parse::<ForgeKind>().map_err(|e| ConfigColumnError {
            column: "forge_kind",
            message: e.to_string(),
        })?;
        Ok(match kind {
            ForgeKind::Github => ForgeConfig::Github(github_config(json)),
            ForgeKind::Gitlab => ForgeConfig::Gitlab(parse_config("forge_config", json)?),
        })
    }
}

/// Mapa de tipos padrão do cadastro Jira (spec §6.3). Tipos fora dele caem
/// no reconhecimento pelo Epic Name.
pub fn default_type_map() -> BTreeMap<String, JiraTypeRole> {
    [
        ("Epic", JiraTypeRole::Epic),
        ("Épico", JiraTypeRole::Epic),
        ("Bug", JiraTypeRole::Bug),
        ("Erro", JiraTypeRole::Bug),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

/// Par rastreador + forja que o cadastro aceita (spec §2, épico #460):
/// GitHub + GitHub, Jira + GitLab e GitLab + GitLab. O modelo comporta os
/// outros, recusados até haver um projeto real.
pub fn supported_combination(tracker: TrackerKind, forge: ForgeKind) -> bool {
    matches!(
        (tracker, forge),
        (TrackerKind::Github, ForgeKind::Github)
            | (TrackerKind::Jira, ForgeKind::Gitlab)
            | (TrackerKind::Gitlab, ForgeKind::Gitlab)
    )
}

/// As combinações de [`supported_combination`], para as mensagens.
pub const SUPPORTED_COMBINATIONS: &str = "github + github, jira + gitlab ou gitlab + gitlab";

/// Prontidão de um ambiente para um projeto Jira + GitLab (spec §8.4):
/// calculada pelo ambiente no boot e a cada ciclo de sync, sem rodar nada na
/// hora da leitura. Vai no `env.info` (`trackers`) e, do ambiente de sync,
/// no `tracker_status` do outbox.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct TrackerReadiness {
    pub owner: String,
    pub repo: String,
    /// Quando o ambiente conferiu (ms).
    pub checked_at: i64,
    pub jira: JiraReadiness,
    pub gitlab: GitlabReadiness,
    /// Leitura do Jira em andamento no ciclo (o primeiro lê issue por
    /// issue e pode levar minutos); `None` = nenhum ciclo lendo agora.
    /// Ausente = ambiente anterior.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub progress: Option<TrackerProgress>,
}

/// Quantas issues do ciclo em andamento já foram lidas (`issue view`). Com
/// `total` 0, o ciclo ainda está listando as chaves (`issue list`) e `done`
/// é quantas já foram listadas.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct TrackerProgress {
    /// Lidas até agora (com ou sem sucesso); na listagem, as chaves listadas.
    pub done: i64,
    /// A ler no ciclo; 0 = ainda listando.
    pub total: i64,
    /// Início do ciclo (ms).
    pub started_at: i64,
}

/// O que o ambiente conferiu do jira-cli.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct JiraReadiness {
    /// Versão do jira-cli (`jira version`); `None` = não encontrado.
    pub cli: Option<String>,
    /// `.config.yml` do jira-cli presente (`jira init`).
    pub config_present: bool,
    /// O `server` do `.config.yml` é a URL da conexão do Jira.
    pub server_matches: bool,
    /// O comando de credencial respondeu com uma linha não vazia.
    pub credential_ok: bool,
    /// A senha veio do cache do ambiente (#236): o comando de credencial
    /// não rodou nesta checagem, e `credential_ok` diz só que ele respondeu
    /// da última vez (#268). O `sync.now` roda o comando de novo. Opcional
    /// no TypeScript: ambiente anterior não manda.
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub credential_cached: bool,
    /// O comando de credencial é o do `config.toml` deste ambiente
    /// (`[credentials]`, #143), não o do cadastro. Opcional no TypeScript:
    /// ambiente anterior não manda.
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub credential_from_env: bool,
    /// `jira me` respondeu com a senha.
    pub me_ok: bool,
    /// Saída do `jira me`: o usuário da credencial do sync, o "eu" do filtro
    /// "só minhas" (#149). O jira-cli imprime o `login` do `.config.yml`,
    /// sem falar com o servidor: o username no Server/DC (no `bearer`, o
    /// `name` do `/myself`, gravado pelo `jira init`) e o e-mail no Cloud.
    /// Compare com `is_assignee`. `None` = `jira me` falhou ou voltou
    /// vazio; ausente no TypeScript = ambiente anterior.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub me: Option<String>,
    /// Versão do Jira (`jira serverinfo`).
    pub server_version: Option<String>,
    /// Motivo da primeira falha, sem a senha.
    pub error: Option<String>,
    /// Catálogo de campos próprios do Jira (`issue.fields.custom` do
    /// `.config.yml`), por nome. Vazio = sem a seção ou ambiente anterior.
    pub custom_fields: Vec<JiraFieldInfo>,
}

/// Um campo próprio do Jira, como o `jira init` o grava no `.config.yml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct JiraFieldInfo {
    /// `customfield_*`.
    pub id: String,
    pub name: String,
    /// `schema.datatype` (`user`, `option`, `string`...); vazio = ausente.
    pub datatype: String,
}

/// O que o ambiente conferiu do glab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct GitlabReadiness {
    /// Versão do glab; `None` = não encontrado.
    pub cli: Option<String>,
    pub credential_ok: bool,
    /// O token veio do cache do ambiente, sem rodar o comando nesta
    /// checagem (#268).
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub credential_cached: bool,
    /// O comando de credencial é o do `config.toml` deste ambiente (#143).
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub credential_from_env: bool,
    /// `glab api version` respondeu com o token.
    pub api_ok: bool,
    /// O token tem o escopo `api` (`personal_access_tokens/self`), que as
    /// sessões precisam para criar issues pelo glab. Só no projeto com
    /// rastreador GitLab; `None` = não conferido (rastreador Jira, ou o
    /// GitLab não diz os escopos do token).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub api_scope: Option<bool>,
    pub error: Option<String>,
}

static GITHUB: TrackerConfig = TrackerConfig::Github(GithubConfig { connection: None });

/// O par (`owner/repo`, rastreador) de que as referências de work item
/// precisam. Todo `Project`/`HubProject` sabe montar o dele.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackerRef<'a> {
    /// `owner` da forja (no GitLab, o caminho sem o último segmento).
    pub owner: &'a str,
    pub repo: &'a str,
    pub tracker: &'a TrackerConfig,
}

impl<'a> TrackerRef<'a> {
    pub fn new(owner: &'a str, repo: &'a str, tracker: &'a TrackerConfig) -> Self {
        TrackerRef {
            owner,
            repo,
            tracker,
        }
    }

    /// Projeto GitHub (issues no próprio repositório).
    pub fn github(owner: &'a str, repo: &'a str) -> Self {
        TrackerRef::new(owner, repo, &GITHUB)
    }
}

impl TrackerRef<'_> {
    /// Caminho do projeto GitLab das issues (`grupo/projeto`): o do
    /// cadastro ou, vazio, o `owner/repo` da forja. `None` fora do GitLab.
    pub fn gitlab_path(&self) -> Option<String> {
        self.tracker.gitlab().map(|c| self.path_of(c))
    }

    fn path_of(&self, c: &GitlabTrackerConfig) -> String {
        match c.path.trim().trim_matches('/') {
            "" => format!("{}/{}", self.owner, self.repo),
            p => p.to_string(),
        }
    }
}

/// Referência completa: `owner/repo#12` no GitHub, `PROJ-5450` no Jira,
/// `grupo/projeto#12` no GitLab.
pub fn item_ref(t: &TrackerRef, n: i64) -> String {
    match t.tracker {
        TrackerConfig::Github(_) => format!("{}/{}#{n}", t.owner, t.repo),
        TrackerConfig::Jira(c) => c.key(n),
        TrackerConfig::Gitlab(c) => format!("{}#{n}", t.path_of(c)),
    }
}

/// Referência curta, dentro do projeto: `#12` no GitHub e no GitLab,
/// `PROJ-5450` no Jira.
pub fn item_short(t: &TrackerRef, n: i64) -> String {
    match t.tracker {
        TrackerConfig::Github(_) | TrackerConfig::Gitlab(_) => format!("#{n}"),
        TrackerConfig::Jira(c) => c.key(n),
    }
}

/// O `{key}` do padrão de branch: `12` no GitHub e no GitLab, `PROJ-5450`
/// no Jira.
pub fn item_key(t: &TrackerRef, n: i64) -> String {
    match t.tracker {
        TrackerConfig::Github(_) | TrackerConfig::Gitlab(_) => n.to_string(),
        TrackerConfig::Jira(c) => c.key(n),
    }
}

/// Link da issue: `https://github.com/owner/repo/issues/12`,
/// `<jira>/browse/PROJ-5450` ou `<gitlab>/grupo/projeto/-/issues/12`, com
/// `tracker_url` o endereço web da conexão do rastreador
/// ([`crate::provider::ResolvedConnections::tracker_url`]; ignorado no
/// GitHub).
pub fn item_url(t: &TrackerRef, tracker_url: &str, n: i64) -> String {
    let base = tracker_url.trim().trim_end_matches('/');
    match t.tracker {
        TrackerConfig::Github(_) => format!("https://github.com/{}/{}/issues/{n}", t.owner, t.repo),
        TrackerConfig::Jira(c) => format!("{base}/browse/{}", c.key(n)),
        TrackerConfig::Gitlab(c) => format!("{base}/{}/-/issues/{n}", t.path_of(c)),
    }
}

impl TrackerKind {
    /// Nome do rastreador nas mensagens: `GitHub`, `Jira` ou `GitLab`.
    pub fn label(self) -> &'static str {
        crate::provider::descriptor(self.into()).label()
    }
}

impl ForgeKind {
    /// Nome da forja nas mensagens: `GitHub` ou `GitLab`.
    pub fn label(self) -> &'static str {
        crate::provider::descriptor(self.into()).label()
    }
}

/// Nome da mudança na forja: `PR` no GitHub, `MR` no GitLab.
pub fn change_label(forge: ForgeKind) -> &'static str {
    match forge {
        ForgeKind::Github => "PR",
        ForgeKind::Gitlab => "MR",
    }
}

/// Referência curta da mudança: `#30` no GitHub, `!30` (o `iid`) no GitLab.
pub fn change_short(forge: ForgeKind, n: i64) -> String {
    match forge {
        ForgeKind::Github => format!("#{n}"),
        ForgeKind::Gitlab => format!("!{n}"),
    }
}

/// `PR #30` ou `MR !30`, para as mensagens.
pub fn change_ref(forge: ForgeKind, n: i64) -> String {
    format!("{} {}", change_label(forge), change_short(forge, n))
}

/// Link da mudança quando a forja não deu um (o sync guarda o `html_url`
/// do PR ou o `web_url` do MR): `https://github.com/<owner>/<repo>/pull/<n>`
/// ou `https://<host>/<path>/-/merge_requests/<iid>`, com `gitlab_host` o
/// host da conexão do GitLab
/// ([`crate::provider::ResolvedConnections::gitlab_host`]; ignorado no
/// GitHub).
pub fn change_url(
    owner: &str,
    repo: &str,
    forge: &ForgeConfig,
    gitlab_host: &str,
    n: i64,
) -> String {
    match forge {
        ForgeConfig::Github(_) => format!("https://github.com/{owner}/{repo}/pull/{n}"),
        ForgeConfig::Gitlab(g) => {
            let path = match g.path.trim_matches('/') {
                "" => format!("{owner}/{repo}"),
                p => p.to_string(),
            };
            format!("https://{gitlab_host}/{path}/-/merge_requests/{n}")
        }
    }
}

/// Como ler uma issue do projeto, para o gestor (spec §13): `gh issue view
/// <n> -R owner/repo` no GitHub; no Jira, o prefixo do jira-cli da conexão
/// ([`ResolvedConnections::jira_prefix`]) com `issue view <KEY>-<n>
/// --plain`; no GitLab, o do glab ([`ResolvedConnections::glab_prefix`])
/// com `issue view <n> -R grupo/projeto`. `<n>` fica para o agente trocar.
pub fn issue_view_cmd(
    owner: &str,
    repo: &str,
    tracker: &TrackerConfig,
    conns: &ResolvedConnections,
) -> String {
    match tracker {
        TrackerConfig::Github(_) => format!("gh issue view <n> -R {owner}/{repo}"),
        TrackerConfig::Jira(j) => format!(
            "{} issue view {}-<n> --plain",
            conns.jira_prefix(),
            j.project_key
        ),
        TrackerConfig::Gitlab(g) => format!(
            "{} issue view <n> -R {}",
            conns.glab_prefix(),
            TrackerRef::new(owner, repo, tracker).path_of(g)
        ),
    }
}

/// Resposta de `tracker.add_issue` no ambiente (#148), repassada como veio
/// pelo `hub.tracker.add_issue`: a issue do Jira (ou do GitLab, #466)
/// trazida ao espelho pelo ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TrackerIssueAdded {
    /// Chave normalizada (`ACME-123`; no GitLab, `grupo/projeto#123`).
    pub key: String,
    /// Número da issue no espelho (o `number` do work item).
    pub number: i64,
    pub title: String,
    /// Já estava no espelho: o rastreador não foi chamado.
    pub already: bool,
    /// Pais lidos e gravados junto (do mais próximo ao épico); vazio = sem
    /// pai ou pai já no espelho.
    pub ancestors: Vec<i64>,
    /// A issue já tem work item neste ambiente: o `pinned_key` a mantém no
    /// espelho. `false` = sai na próxima reconciliação com poda, a menos que
    /// ganhe um work item (ou entre no JQL ou no filtro) antes.
    pub work_item: bool,
    /// A issue foi gravada, mas um pai não foi lido (o motivo).
    pub warning: Option<String>,
}

/// Hash do corpo (descrição) de uma issue, para saber se o texto mudou sem
/// guardá-lo no espelho (#397). Ignora o que não é mudança de texto: fim de
/// linha `\r\n` e espaços das pontas. Corpo vazio = `None`-equivalente, mas
/// ainda com hash (a issue sem corpo é leitura válida). FNV-1a de 64 bits,
/// estável entre versões.
pub fn body_hash(body: &str) -> String {
    let text = body.replace("\r\n", "\n");
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.trim().as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Dois identificadores de usuário do rastreador são a mesma pessoa:
/// iguais sem diferenciar maiúsculas, depois de tirar os espaços das pontas
/// (#149). Vazio nunca bate.
pub fn same_identity(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    !a.is_empty() && a.to_lowercase() == b.to_lowercase()
}

/// `me` (o "eu" do rastreador: `jira me` ou o login do token do GitHub) é
/// um dos responsáveis da issue? `assignees` traz todos os identificadores
/// conhecidos de cada responsável (no Jira, `name`, `key`, `accountId` e
/// `emailAddress`, os que vierem; no GitHub, os `login`), e basta um bater
/// ([`same_identity`]).
pub fn is_assignee(assignees: &[String], me: &str) -> bool {
    assignees.iter().any(|a| same_identity(a, me))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn body_hash_ignora_fim_de_linha_e_espacos_das_pontas() {
        let base = body_hash("linha 1\nlinha 2");
        assert_eq!(body_hash("linha 1\r\nlinha 2\r\n"), base);
        assert_eq!(body_hash("\n  linha 1\nlinha 2  \n"), base);
        assert_ne!(body_hash("linha 1\nlinha 3"), base);
        assert_eq!(base.len(), 16);
    }

    fn jira() -> TrackerConfig {
        TrackerConfig::Jira(JiraConfig {
            project_key: "PROJ".into(),
            epic_link_field: "customfield_10601".into(),
            type_map: [("Épico".to_string(), JiraTypeRole::Epic)].into(),
            ..Default::default()
        })
    }

    #[test]
    fn tipos_do_projeto_sao_tipos_de_conexao() {
        for k in TrackerKind::ALL {
            assert_eq!(ProviderKind::from(*k).as_str(), k.as_str());
        }
        for k in ForgeKind::ALL {
            assert_eq!(ProviderKind::from(*k).as_str(), k.as_str());
        }
        assert_eq!(jira().provider(), ProviderKind::Jira);
        assert_eq!(ForgeKind::Gitlab.label(), "GitLab");
    }

    #[test]
    fn mudanca_na_forja_pr_ou_mr() {
        let gl = ForgeConfig::Gitlab(GitlabConfig {
            path: "grupo/projeto/app".into(),
            ..Default::default()
        });
        assert_eq!(change_ref(ForgeKind::Github, 30), "PR #30");
        assert_eq!(change_ref(ForgeKind::Gitlab, 30), "MR !30");
        assert_eq!(ForgeKind::Gitlab.label(), "GitLab");
        assert_eq!(
            change_url("o", "r", &ForgeConfig::Github(Default::default()), "", 30),
            "https://github.com/o/r/pull/30"
        );
        assert_eq!(
            change_url("grupo/projeto", "app", &gl, "gitlab.example.com", 7),
            "https://gitlab.example.com/grupo/projeto/app/-/merge_requests/7"
        );
    }

    #[test]
    fn referencias_do_github_sao_as_de_hoje() {
        let t = TrackerRef::github("deep-ion-ai", "ctower-agents");
        assert_eq!(item_ref(&t, 12), "deep-ion-ai/ctower-agents#12");
        assert_eq!(item_short(&t, 12), "#12");
        assert_eq!(item_key(&t, 12), "12");
        assert_eq!(
            item_url(&t, "", 12),
            "https://github.com/deep-ion-ai/ctower-agents/issues/12"
        );
    }

    #[test]
    fn referencias_do_jira_usam_a_chave_derivada() {
        let cfg = jira();
        let t = TrackerRef::new("grupo/projeto", "app", &cfg);
        assert_eq!(item_ref(&t, 5450), "PROJ-5450");
        assert_eq!(item_short(&t, 5450), "PROJ-5450");
        assert_eq!(item_key(&t, 5450), "PROJ-5450");
        assert_eq!(
            item_url(&t, "https://jira.example.com/", 5450),
            "https://jira.example.com/browse/PROJ-5450"
        );
    }

    #[test]
    fn numero_a_partir_da_chave() {
        let cfg = jira();
        let c = cfg.jira().unwrap();
        assert_eq!(c.number_from_key("PROJ-5450"), Some(5450));
        for k in [
            "OUTRO-5450",
            "PROJ5450",
            "PROJ-",
            "PROJ-12a",
            "PROJ-0",
            "X-1",
        ] {
            assert_eq!(c.number_from_key(k), None, "{k}");
        }
    }

    /// #275: a conexão GitHub do projeto vai no fio ao lado do `kind`; o
    /// rastreador manda sobre a forja.
    #[test]
    fn conexao_github_no_fio_e_no_projeto() {
        let t: TrackerConfig =
            serde_json::from_value(json!({ "kind": "github", "connection": 7 })).unwrap();
        assert_eq!(t.github().unwrap().connection, Some(7));
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            json!({ "kind": "github", "connection": 7 })
        );
        let f = ForgeConfig::Github(GithubConfig {
            connection: Some(8),
        });
        assert_eq!(github_connection(&t, &f), Some(7));
        assert_eq!(github_connection(&TrackerConfig::default(), &f), Some(8));
        assert_eq!(
            github_connection(&TrackerConfig::default(), &ForgeConfig::default()),
            None
        );
    }

    #[test]
    fn protocolo_marca_o_tipo_e_aceita_ausencia_como_github() {
        assert_eq!(
            serde_json::to_value(TrackerConfig::Github(Default::default())).unwrap(),
            json!({ "kind": "github" })
        );
        assert_eq!(
            serde_json::to_value(ForgeConfig::Github(Default::default())).unwrap(),
            json!({ "kind": "github" })
        );
        let v = serde_json::to_value(jira()).unwrap();
        assert_eq!(v["kind"], "jira");
        assert_eq!(v["project_key"], "PROJ");
        assert_eq!(v["type_map"], json!({ "Épico": "epic" }));
        let volta: TrackerConfig = serde_json::from_value(v).unwrap();
        assert_eq!(volta, jira());
        // Campos ausentes ficam vazios.
        let f: ForgeConfig =
            serde_json::from_value(json!({ "kind": "gitlab", "connection": 8 })).unwrap();
        assert_eq!(f.gitlab().unwrap().connection, Some(8));
        assert_eq!(f.gitlab().unwrap().path, "");
    }

    fn gitlab() -> TrackerConfig {
        TrackerConfig::Gitlab(GitlabTrackerConfig {
            path: "grupo/projeto/app".into(),
            epic_label: "épico".into(),
            label_map: [
                ("bug".to_string(), GitlabLabelRole::Bug),
                ("Manutenção".to_string(), GitlabLabelRole::Chore),
            ]
            .into(),
            labels: vec!["time-a".into()],
            milestone: "v1.0".into(),
            max_issues: 50,
            connection: Some(8),
        })
    }

    #[test]
    fn referencias_do_gitlab_usam_o_caminho_do_projeto() {
        let cfg = gitlab();
        let t = TrackerRef::new("grupo/projeto", "app", &cfg);
        assert_eq!(item_ref(&t, 12), "grupo/projeto/app#12");
        assert_eq!(item_short(&t, 12), "#12");
        assert_eq!(item_key(&t, 12), "12");
        assert_eq!(
            item_url(&t, "https://gitlab.example.com/", 12),
            "https://gitlab.example.com/grupo/projeto/app/-/issues/12"
        );
        assert_eq!(t.gitlab_path().as_deref(), Some("grupo/projeto/app"));
        assert_eq!(TrackerRef::github("o", "r").gitlab_path(), None);
        // Sem caminho no cadastro, o `owner/repo` da forja.
        let vazio = TrackerConfig::Gitlab(GitlabTrackerConfig::default());
        let t = TrackerRef::new("grupo", "app", &vazio);
        assert_eq!(item_ref(&t, 3), "grupo/app#3");
        assert_eq!(
            item_url(&t, "https://gitlab.example.com", 3),
            "https://gitlab.example.com/grupo/app/-/issues/3"
        );
    }

    #[test]
    fn rastreador_gitlab_no_fio_e_nas_colunas() {
        let cfg = gitlab();
        assert_eq!(cfg.kind(), TrackerKind::Gitlab);
        assert_eq!(cfg.provider(), ProviderKind::Gitlab);
        assert_eq!(cfg.connection(), Some(8));
        assert!(cfg.jira().is_none() && cfg.github().is_none());
        let v = serde_json::to_value(&cfg).unwrap();
        assert_eq!(
            v,
            json!({
                "kind": "gitlab",
                "path": "grupo/projeto/app",
                "epic_label": "épico",
                "label_map": { "Manutenção": "chore", "bug": "bug" },
                "labels": ["time-a"],
                "milestone": "v1.0",
                "max_issues": 50,
                "connection": 8,
            })
        );
        assert_eq!(serde_json::from_value::<TrackerConfig>(v).unwrap(), cfg);
        let (k, j) = (cfg.kind().as_str(), cfg.config_json());
        assert_eq!(k, "gitlab");
        assert!(!j.contains("\"kind\""), "{j}");
        assert_eq!(TrackerConfig::from_columns(k, &j).unwrap(), cfg);
        // Campos ausentes: os padrões.
        let min = TrackerConfig::from_columns("gitlab", "{}").unwrap();
        let g = min.gitlab().unwrap();
        assert_eq!(g, &GitlabTrackerConfig::default());
        assert_eq!(
            (g.epic_label.as_str(), g.max_issues, g.connection),
            ("epic", DEFAULT_MAX_ISSUES, None)
        );
        assert!(g.label_map.is_empty() && g.labels.is_empty() && g.milestone.is_empty());
        assert!(!min.config_json().contains("connection"));
        let err = TrackerConfig::from_columns("gitlab", "[").unwrap_err();
        assert_eq!(err.column, "tracker_config");
        // Papel desconhecido no mapa é recusado.
        assert!(serde_json::from_value::<TrackerConfig>(
            json!({ "kind": "gitlab", "label_map": { "x": "epic" } })
        )
        .is_err());
    }

    #[test]
    fn papeis_das_labels_do_gitlab_sem_caixa() {
        let cfg = gitlab();
        let g = cfg.gitlab().unwrap();
        assert_eq!(g.label_role("BUG"), Some(GitlabLabelRole::Bug));
        assert_eq!(g.label_role(" manutenção "), Some(GitlabLabelRole::Chore));
        assert_eq!(g.label_role("épico"), None);
        assert!(g.is_epic_label("Épico") && !g.is_epic_label("bug"));
        assert_eq!(g.issue_limit(), 50);
        let grande = GitlabTrackerConfig {
            max_issues: 1_000_000,
            ..g.clone()
        };
        assert_eq!(grande.issue_limit(), MAX_ISSUES_CEILING as usize);
        let sem = GitlabTrackerConfig {
            epic_label: String::new(),
            ..g.clone()
        };
        assert!(!sem.is_epic_label(""));
        assert_eq!(
            default_label_map(),
            [("bug".to_string(), GitlabLabelRole::Bug)].into()
        );
    }

    #[test]
    fn combinacoes_suportadas() {
        use ForgeKind as F;
        use TrackerKind as T;
        assert!(supported_combination(T::Github, F::Github));
        assert!(supported_combination(T::Jira, F::Gitlab));
        assert!(supported_combination(T::Gitlab, F::Gitlab));
        assert!(!supported_combination(T::Github, F::Gitlab));
        assert!(!supported_combination(T::Gitlab, F::Github));
        assert!(!supported_combination(T::Jira, F::Github));
        let m = default_type_map();
        assert_eq!(m.get("Épico"), Some(&JiraTypeRole::Epic));
        assert_eq!(m.get("Erro"), Some(&JiraTypeRole::Bug));
    }

    #[test]
    fn prontidao_com_campos_ausentes_fica_vazia() {
        let r: TrackerReadiness = serde_json::from_value(json!({
            "owner": "grupo/projeto", "repo": "app", "checked_at": 1,
            "jira": { "cli": "1.7.0", "me_ok": true }
        }))
        .unwrap();
        assert_eq!(r.jira.cli.as_deref(), Some("1.7.0"));
        assert!(r.jira.me_ok && !r.jira.credential_ok);
        assert_eq!(r.gitlab, GitlabReadiness::default());
        assert!(r.jira.custom_fields.is_empty(), "ambiente anterior");
    }

    #[test]
    fn identidade_sem_caixa_e_qualquer_identificador() {
        let ids = vec![
            "fulano".to_string(),
            "JIRAUSER10001".to_string(),
            "Fulano@Example.com".to_string(),
        ];
        assert!(is_assignee(&ids, "FULANO"));
        assert!(is_assignee(&ids, " fulano@example.com "));
        assert!(is_assignee(&ids, "jirauser10001"));
        assert!(!is_assignee(&ids, "beltrano"));
        assert!(!is_assignee(&ids, ""));
        assert!(!is_assignee(&[String::new()], ""));
        assert!(!is_assignee(&[], "fulano"));
    }

    /// `me` vai e volta; o JSON de um ambiente anterior (sem a chave) lê
    /// `None`, e `None` não sai no JSON.
    #[test]
    fn me_do_jira_opcional() {
        let j = JiraReadiness {
            me: Some("fulano".into()),
            ..Default::default()
        };
        let v = serde_json::to_value(&j).unwrap();
        assert_eq!(v["me"], json!("fulano"));
        assert_eq!(serde_json::from_value::<JiraReadiness>(v).unwrap(), j);
        let v = serde_json::to_value(JiraReadiness::default()).unwrap();
        assert!(v.get("me").is_none());
        assert_eq!(
            serde_json::from_value::<JiraReadiness>(json!({ "me_ok": true }))
                .unwrap()
                .me,
            None
        );
    }

    #[test]
    fn catalogo_de_campos_ida_e_volta_e_hub_anterior() {
        let j = JiraReadiness {
            custom_fields: vec![JiraFieldInfo {
                id: "customfield_10099".into(),
                name: "Responsável pela implementação".into(),
                datatype: "user".into(),
            }],
            ..Default::default()
        };
        let v = serde_json::to_value(&j).unwrap();
        assert_eq!(
            v["custom_fields"],
            json!([{ "id": "customfield_10099", "name": "Responsável pela implementação", "datatype": "user" }])
        );
        assert_eq!(
            serde_json::from_value::<JiraReadiness>(v.clone()).unwrap(),
            j
        );
        // Hub anterior lê o JSON novo ignorando a chave (sem deny_unknown_fields);
        // aqui, o JSON antigo (sem a chave) e um item sem `datatype`.
        let mut old = v;
        old.as_object_mut().unwrap().remove("custom_fields");
        assert_eq!(
            serde_json::from_value::<JiraReadiness>(old).unwrap(),
            JiraReadiness::default()
        );
        let f: JiraFieldInfo =
            serde_json::from_value(json!({ "id": "cf_1", "name": "X" })).unwrap();
        assert_eq!(f.datatype, "");
    }

    #[test]
    fn colunas_ida_e_volta() {
        assert_eq!(
            TrackerConfig::Github(Default::default()).config_json(),
            "{}"
        );
        assert_eq!(
            TrackerConfig::from_columns("github", "{}").unwrap(),
            TrackerConfig::Github(Default::default())
        );
        let cfg = jira();
        let (k, j) = (cfg.kind().as_str(), cfg.config_json());
        assert_eq!(k, "jira");
        assert!(!j.contains("\"kind\""), "{j}");
        assert_eq!(TrackerConfig::from_columns(k, &j).unwrap(), cfg);

        let forge = ForgeConfig::Gitlab(GitlabConfig {
            path: "grupo/projeto/app".into(),
            connection: Some(8),
            ..Default::default()
        });
        assert_eq!(
            ForgeConfig::from_columns(forge.kind().as_str(), &forge.config_json()).unwrap(),
            forge
        );
        assert_eq!(
            ForgeConfig::from_columns("github", "lixo").unwrap(),
            ForgeConfig::Github(Default::default())
        );
        let gh = ForgeConfig::Github(GithubConfig {
            connection: Some(3),
        });
        assert_eq!(gh.config_json(), r#"{"connection":3}"#);
        assert_eq!(
            ForgeConfig::from_columns("github", &gh.config_json()).unwrap(),
            gh
        );

        let err = TrackerConfig::from_columns("linear", "{}").unwrap_err();
        assert_eq!(err.column, "tracker_kind");
        let err = TrackerConfig::from_columns("jira", "[").unwrap_err();
        assert_eq!(err.column, "tracker_config");
    }

    #[test]
    fn modo_sprint_ativa_e_limite() {
        // Cadastro anterior, sem os campos: JQL do cadastro com limite 100.
        let j: JiraConfig =
            serde_json::from_value(json!({ "project_key": "P", "jql": " labels = web " })).unwrap();
        assert!(!j.active_sprint_only);
        assert_eq!(j.max_issues, 100);
        assert_eq!(j.effective_jql(), "labels = web");
        assert_eq!(j.issue_limit(), Some(100));
        let s = JiraConfig {
            active_sprint_only: true,
            max_issues: 7,
            ..j.clone()
        };
        assert_eq!(s.effective_jql(), "sprint in openSprints()");
        assert_eq!(s.issue_limit(), None);
        let grande = JiraConfig {
            max_issues: 1_000_000,
            ..j
        };
        assert_eq!(grande.issue_limit(), Some(MAX_ISSUES_CEILING as usize));
    }

    /// Projeto gravado no hub no formato da #237 (sem os campos antigos,
    /// com a conexão) carrega; um JSON ainda com eles (cache de um ambiente
    /// anterior) também, e os campos não voltam ao gravar (#277).
    #[test]
    fn cadastro_com_conexao_carrega_e_campos_antigos_sao_ignorados() {
        let atual = r#"{"project_key":"ACME","jql":"labels = web","epic_link_field":"",
            "epic_name_field":"","type_map":{},"connection":3}"#;
        let t = TrackerConfig::from_columns("jira", atual).unwrap();
        assert_eq!(t.jira().unwrap().connection, Some(3));
        let antigo = r#"{"url":"https://jira.example.com","project_key":"ACME",
            "credential_cmd":"pass show jira","config_file":"/tmp/jira.yml","connection":3}"#;
        let t = TrackerConfig::from_columns("jira", antigo).unwrap();
        assert_eq!(t.jira().unwrap().project_key, "ACME");
        let v: serde_json::Value = serde_json::from_str(&t.config_json()).unwrap();
        for k in ["url", "credential_cmd", "config_file"] {
            assert!(v.get(k).is_none(), "{v}");
        }
        let f = ForgeConfig::from_columns(
            "gitlab",
            r#"{"host":"gitlab.example.com","path":"acme/acme-web","clone_url":"",
                "credential_cmd":"pass show gl","connection":4}"#,
        )
        .unwrap();
        assert_eq!(f.gitlab().unwrap().connection, Some(4));
        assert!(!f.config_json().contains("host"), "{}", f.config_json());
    }
}
