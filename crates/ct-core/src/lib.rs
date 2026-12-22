//! Domínio do Control Tower: tipos, máquinas de estado e regras puras (sem
//! I/O, exceto os arquivos privados de `files`).

pub mod approval;
pub mod autonomy;
pub mod branch;
mod clock;
mod credentials;
pub mod docs;
pub mod epic_run;
pub mod files;
pub mod guard;
mod lock;
mod logs;
pub mod plan;
pub mod release;
#[macro_use]
mod model;
pub mod provider;
mod repo_url;
pub mod sensitive;
pub mod session_templates;
pub mod tracker;
pub mod wip;

pub use approval::{ApprovalConfig, APPROVAL_REFUSAL_PREFIX, DEFAULT_APPROVAL_LABEL};
pub use autonomy::{AlignStrategy, AutonomyConfig, AutonomyReport, AutonomyState};
pub use clock::{civil_from_days, hlc, now_ms, parse_iso8601, utc_stamp};
pub use credentials::{
    convert_credentials, ConnectionOverride, ConnectionOverrides, CredentialOverride,
    CredentialOverrides, EnvSource, ProjectConnections, SharedCredentials,
};
pub use docs::DocsConfig;
pub use epic_run::{
    area_overlaps, areas_overlap, normalize_area, normalize_areas, EPIC_AREAS_MAX,
    EPIC_AREA_MAX_CHARS, EPIC_RUN_PARALLEL_CEILING, EPIC_RUN_PARALLEL_DEFAULT,
};
pub use lock::Lock;
pub use logs::LogsConfig;
pub use model::*;
pub use provider::{ProjectEndpoints, ResolvedConnections};
pub use release::{
    ReleaseConfig, ReleaseStatus, ReleaseStep, RELEASE_SESSION_KIND, RELEASE_WORK_ITEM,
};
pub use repo_url::{github_repo_from_url, repo_from_url, RepoRef};
pub use sensitive::{default_sensitive_paths, is_sensitive, normalize_sensitive_paths};
pub use session_templates::SessionTemplates;
pub use tracker::{
    body_hash, change_label, change_ref, change_short, change_url, default_label_map,
    default_type_map, github_connection, is_assignee, issue_view_cmd, item_key, item_ref,
    item_short, item_url, same_identity, same_label, supported_combination, ForgeConfig, ForgeKind,
    GithubConfig, GitlabConfig, GitlabLabelRole, GitlabReadiness, GitlabTrackerConfig, JiraConfig,
    JiraExtraField, JiraFieldInfo, JiraReadiness, JiraTypeRole, Sprint, SprintState, TrackerConfig,
    TrackerKind, TrackerProgress, TrackerReadiness, TrackerRef, ACTIVE_SPRINT_JQL,
    DEFAULT_GITLAB_EPIC_LABEL, DEFAULT_MAX_ISSUES, MAX_ISSUES_CEILING, MAX_JIRA_EXTRA_FIELDS,
    SUPPORTED_COMBINATIONS,
};
pub use wip::{WipLimits, WipUsage, WIP_LIMIT_REACHED};

// "Adicionar issue pelo ID" (#148).
pub use tracker::TrackerIssueAdded;

/// Versão do Control Tower (a do workspace).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Commit do build (`git rev-parse HEAD`); vazio se compilado fora do git.
pub const BUILD_COMMIT: &str = env!("CTOWER_COMMIT");
