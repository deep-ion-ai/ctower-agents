//! MRs e branches do GitLab pelo [glab](https://gitlab.com/gitlab-org/cli)
//! (spec do Jira e GitLab §7.2, §7.3, issue #350), no mesmo molde do
//! `ct-jira`: sem rede própria, o `glab` roda como processo externo, com
//! prazo, sem TTY e com `stdin` nulo.
//!
//! - [`Glab`]: as chamadas (`version`, `api version`, `mr list`, a ponta e o
//!   `DELETE` da branch remota), com `GITLAB_HOST` do cadastro e
//!   `GITLAB_TOKEN` do comando de credencial só no ambiente do processo
//!   filho. A configuração global do glab no ambiente não é tocada;
//! - [`mr_row`]: o JSON do MR (`mr list -F json`) → linha do espelho, com o
//!   `iid` no lugar do número do PR;
//! - [`Glab::list_issues`], [`Glab::issue`] e [`Glab::hierarchy`] (#462): as
//!   issues do projeto por `updated_after` (paginadas, com prazo), uma issue
//!   e os itens filhos dela na hierarquia de work items (GraphQL), e
//!   [`issue_row`]: o JSON da issue → linha do espelho (`issue_cache`), com
//!   o papel pelas labels do cadastro;
//! - [`Glab::mr_checks`], [`Glab::mr_reviews`] e [`Glab::job_trace_tail`]
//!   (#134): o pipeline e as discussões do MR no formato do espelho do
//!   GitHub (`PrCheck`, `ReviewThread`, `ChangesRequest`) e o fim do log de
//!   um job.

mod cli;
mod feedback;
mod issue;
mod mr;

#[cfg(any(test, feature = "test-support"))]
pub mod fake;

pub use cli::{encode, parse_cli_version, GitlabError, Glab, DEADLINE, PAGE_SIZE};
pub use feedback::{
    access_association, discussion_thread, job_check, job_conclusion, pick_pipeline,
    reviewer_changes, tail_lines, Associations, MrReviews, TRACE_MAX_BYTES,
};
pub use issue::{
    assignee_ids, description_markdown, issue_row, issue_state, Hierarchy, IssueQuery,
    LIST_DEADLINE,
};
pub use mr::{mr_row, mr_state};
