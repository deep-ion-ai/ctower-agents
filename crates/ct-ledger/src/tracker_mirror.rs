//! Espelho do rastreador enviado ao hub pelo ambiente de sync de um projeto
//! Jira (spec do Jira e GitLab §5.3, issues #349 e #350): `issue_mirror`
//! com as issues que mudaram, `pr_mirror` com os MRs que mudaram (com os
//! checks do head e o review do MR, #134, que também o põem de novo no
//! outbox quando mudam) e
//! `tracker_status` ao fim de cada ciclo. Nada entra no
//! outbox sem `sync_role = 1`: os outros ambientes atribuídos sincronizam
//! só para uso local.

use crate::{
    IssueMirrorChange, IssueRow, Ledger, MirrorFeedback, MirrorPr, PrMirrorChange, PrRow, Result,
    SyncChange, TrackerStatusChange,
};
use ct_core::{now_ms, PrState, TrackerKind, TrackerReadiness};
use rusqlite::OptionalExtension;

impl Ledger {
    /// Este ambiente envia o espelho do projeto: é o de sync e o rastreador
    /// é lido pelo ambiente, Jira ou GitLab ([`TrackerKind::synced_by_env`];
    /// o hub sincroniza os GitHub sozinho).
    pub(crate) fn mirrors_tracker(&self, project_id: i64) -> Result<bool> {
        let row: Option<(bool, String)> = self
            .conn
            .query_row(
                "SELECT sync_role = 1, tracker_kind FROM project WHERE id = ?1",
                [project_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.is_some_and(|(sync, kind)| {
            sync && kind
                .parse::<TrackerKind>()
                .is_ok_and(TrackerKind::synced_by_env)
        }))
    }

    pub(crate) fn enqueue_issue_row(&self, owner: &str, repo: &str, i: &IssueRow) -> Result<()> {
        self.enqueue(&SyncChange::IssueMirror(IssueMirrorChange {
            owner: owner.to_string(),
            repo: repo.to_string(),
            issue: i.clone(),
            removed: false,
        }))
    }

    /// Tira do espelho as issues que saíram do JQL do projeto (o sync do
    /// Jira decide quais; a issue com work item fica sempre, por garantia).
    /// No ambiente de sync, cada uma vai ao outbox como `issue_mirror` com
    /// `removed`, para o hub apagar também. Devolve quantas saíram.
    pub fn remove_tracker_issues(&self, project_id: i64, numbers: &[i64]) -> Result<usize> {
        self.atomic(|| {
            let mirror = self.mirrors_tracker(project_id)?;
            let (owner, repo) = self.project_slug(project_id)?;
            let mut n = 0;
            for &gh in numbers {
                let Some(issue) = self.get_issue(project_id, gh)? else {
                    continue;
                };
                if self.find_work_item(project_id, gh)?.is_some() {
                    continue;
                }
                self.remove_issue_row(project_id, &owner, &repo, issue, mirror)?;
                n += 1;
            }
            Ok(n)
        })
    }

    /// Apaga a issue do `issue_cache` e, no ambiente de sync (`mirror`),
    /// põe no outbox o `issue_mirror` com `removed`, para o hub apagar
    /// também. Quem chama abre a transação.
    pub(crate) fn remove_issue_row(
        &self,
        project_id: i64,
        owner: &str,
        repo: &str,
        issue: IssueRow,
        mirror: bool,
    ) -> Result<()> {
        self.gh().delete_issue(project_id, issue.gh_number)?;
        if mirror {
            self.enqueue(&SyncChange::IssueMirror(IssueMirrorChange {
                owner: owner.to_string(),
                repo: repo.to_string(),
                issue,
                removed: true,
            }))?;
        }
        Ok(())
    }

    /// Checks e review do MR no espelho deste ambiente (#134): os checks só
    /// do MR aberto, como no `pr_checks`.
    fn mirror_feedback(&self, project_id: i64, pr: &PrRow) -> Result<MirrorFeedback> {
        let checks = match pr.state {
            PrState::Open => self.gh().pr_checks(project_id, pr.number)?,
            _ => None,
        };
        let f = self.gh().feedback_of(project_id, pr.clone())?;
        Ok(MirrorFeedback {
            checks,
            reviews_read_at: f.read_at_updated,
            threads: f.threads,
            changes_requested: f.changes_requested,
        })
    }

    /// MR do espelho sem o `work_item_id` local: o hub acha o work item pelo
    /// número dele (`gh_number`). Vai com os checks e o review do MR
    /// (#134).
    pub(crate) fn enqueue_pr_row(&self, owner: &str, repo: &str, pr: &PrRow) -> Result<()> {
        let wi = self.get_work_item(pr.work_item_id)?;
        let feedback = self.mirror_feedback(wi.project_id, pr)?;
        self.enqueue(&SyncChange::PrMirror(PrMirrorChange {
            owner: owner.to_string(),
            repo: repo.to_string(),
            gh_number: wi.gh_number,
            pr: MirrorPr {
                number: pr.number,
                head: pr.head.clone(),
                base: pr.base.clone(),
                state: pr.state,
                url: pr.url.clone(),
                updated_at: pr.updated_at,
                head_sha: pr.head_sha.clone(),
            },
            feedback: Some(feedback),
        }))
    }

    /// Põe de novo no outbox os MRs `numbers` do projeto, com os checks e o
    /// review de agora (#134): o feedback mudou sem o MR mudar. Só no
    /// ambiente de sync; quem chama abre a transação. Devolve quantos
    /// entraram.
    pub(crate) fn enqueue_pr_numbers(&self, project_id: i64, numbers: &[i64]) -> Result<usize> {
        if numbers.is_empty() || !self.mirrors_tracker(project_id)? {
            return Ok(0);
        }
        let (owner, repo) = self.project_slug(project_id)?;
        let mut n = 0;
        let mut seen = std::collections::BTreeSet::new();
        for &number in numbers {
            if !seen.insert(number) {
                continue;
            }
            if let Some(pr) = self.gh().get_pr(project_id, number)? {
                self.enqueue_pr_row(&owner, &repo, &pr)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Põe no outbox o espelho completo do projeto (todas as issues e todos
    /// os MRs do cache), para o hub não depender do que o ambiente de sync
    /// anterior mandou. Só no ambiente de sync; devolve quantas linhas
    /// entraram.
    pub fn enqueue_issue_mirror(&self, project_id: i64) -> Result<usize> {
        self.atomic(|| {
            if !self.mirrors_tracker(project_id)? {
                return Ok(0);
            }
            let (owner, repo) = self.project_slug(project_id)?;
            let issues = self.list_issues(project_id)?;
            for i in &issues {
                self.enqueue_issue_row(&owner, &repo, i)?;
            }
            let prs = self.gh_list_prs(project_id)?;
            for pr in &prs {
                self.enqueue_pr_row(&owner, &repo, pr)?;
            }
            Ok(issues.len() + prs.len())
        })
    }

    /// Fim de um ciclo de sync do projeto, com ou sem erro: o `sync_state`
    /// local e a prontidão conferida viram o `tracker_status` do outbox. Só
    /// no ambiente de sync; `false` = nada entrou.
    pub fn enqueue_tracker_status(
        &self,
        project_id: i64,
        readiness: &TrackerReadiness,
    ) -> Result<bool> {
        if !self.mirrors_tracker(project_id)? {
            return Ok(false);
        }
        let (owner, repo) = self.project_slug(project_id)?;
        let st = self.sync_state(project_id)?;
        self.enqueue(&SyncChange::TrackerStatus(TrackerStatusChange {
            owner,
            repo,
            last_attempt_at: st.as_ref().map_or_else(now_ms, |s| s.last_attempt_at),
            last_ok_at: st.as_ref().and_then(|s| s.last_ok_at),
            failures: st.as_ref().map_or(0, |s| s.failures),
            failing_since: st.as_ref().and_then(|s| s.failing_since),
            last_error: st.and_then(|s| s.last_error),
            readiness: readiness.clone(),
        }))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::ledger_with_project;
    use crate::{GithubSnapshot, IssueRow, Ledger, PrRow, SyncChange};
    use ct_core::{PrState, TrackerReadiness, WorkItemKind};

    fn issue(n: i64, title: &str) -> IssueRow {
        IssueRow {
            gh_number: n,
            title: title.into(),
            state: "open".into(),
            labels: vec![],
            parent_number: None,
            has_sub_issues: false,
            url: format!("https://jira.exemplo.test/browse/P-{n}"),
            updated_at: 1,
            ..Default::default()
        }
    }

    fn snap(project_id: i64, issues: Vec<IssueRow>) -> GithubSnapshot {
        GithubSnapshot {
            project_id,
            issues,
            prs: vec![],
            etags: vec![],
            synced_at: 100,
            gone: Vec::new(),
            me: None,
            pr_checks: None,
        }
    }

    fn set_role(l: &Ledger, id: i64, jira: bool, sync: bool) {
        set_kind(l, id, if jira { "jira" } else { "github" }, sync);
    }

    fn set_kind(l: &Ledger, id: i64, kind: &str, sync: bool) {
        let config = match kind {
            "jira" => r#"{"project_key":"P"}"#,
            "gitlab" => r#"{"path":"grupo/app"}"#,
            _ => "{}",
        };
        l.conn
            .execute(
                "UPDATE project SET tracker_kind = ?2, tracker_config = ?3, sync_role = ?4
                 WHERE id = ?1",
                rusqlite::params![id, kind, config, sync],
            )
            .unwrap();
    }

    fn mirrors(l: &Ledger) -> Vec<IssueRow> {
        l.outbox_pending(1000)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.change {
                SyncChange::IssueMirror(m) => Some(m.issue),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn so_o_ambiente_de_sync_de_projeto_jira_enfileira() {
        for (jira, sync, expected) in [(true, true, 1), (true, false, 0), (false, true, 0)] {
            let (l, p) = ledger_with_project();
            set_role(&l, p.id, jira, sync);
            l.outbox_ack(i64::MAX).unwrap();
            let a = l.apply_github(&snap(p.id, vec![issue(5, "a")])).unwrap();
            assert_eq!(a.mirrored, expected, "jira={jira} sync={sync}");
            assert_eq!(mirrors(&l).len(), expected);
            let r = TrackerReadiness::default();
            assert_eq!(l.enqueue_tracker_status(p.id, &r).unwrap(), expected == 1);
            assert_eq!(l.enqueue_issue_mirror(p.id).unwrap(), expected);
        }
    }

    /// Rastreador GitLab (épico #460): o ambiente de sync também envia o
    /// espelho.
    #[test]
    fn ambiente_de_sync_de_projeto_gitlab_enfileira() {
        for (sync, expected) in [(true, 1), (false, 0)] {
            let (l, p) = ledger_with_project();
            set_kind(&l, p.id, "gitlab", sync);
            l.outbox_ack(i64::MAX).unwrap();
            let a = l.apply_github(&snap(p.id, vec![issue(5, "a")])).unwrap();
            assert_eq!(a.mirrored, expected, "sync={sync}");
            let r = TrackerReadiness::default();
            assert_eq!(l.enqueue_tracker_status(p.id, &r).unwrap(), expected == 1);
        }
    }

    #[test]
    fn so_as_linhas_que_mudaram_entram() {
        let (l, p) = ledger_with_project();
        set_role(&l, p.id, true, true);
        l.apply_github(&snap(p.id, vec![issue(5, "a"), issue(6, "b")]))
            .unwrap();
        l.outbox_ack(i64::MAX).unwrap();
        let a = l
            .apply_github(&snap(p.id, vec![issue(5, "a"), issue(6, "b2")]))
            .unwrap();
        assert_eq!((a.issues, a.mirrored), (2, 1));
        let m = mirrors(&l);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].title, "b2");
        // O espelho completo leva tudo o que está no cache.
        assert_eq!(l.enqueue_issue_mirror(p.id).unwrap(), 2);
        assert_eq!(mirrors(&l).len(), 2);
    }

    fn mr(n: i64, wi: i64, state: PrState) -> PrRow {
        PrRow {
            number: n,
            work_item_id: wi,
            head: "P-5".into(),
            base: "develop".into(),
            state,
            url: format!("https://git.exemplo.test/g/r/-/merge_requests/{n}"),
            updated_at: 1,
            head_sha: Some("abc".into()),
        }
    }

    fn pr_mirrors(l: &Ledger) -> Vec<crate::PrMirrorChange> {
        l.outbox_pending(1000)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.change {
                SyncChange::PrMirror(m) => Some(m),
                _ => None,
            })
            .collect()
    }

    /// Critério de aceite da #350: o ambiente de sync enfileira o MR que
    /// mudou como `pr_mirror`, com o número do work item; os outros não.
    #[test]
    fn mr_que_mudou_entra_como_pr_mirror_so_no_ambiente_de_sync() {
        for (sync, expected) in [(true, 1), (false, 0)] {
            let (l, p) = ledger_with_project();
            set_role(&l, p.id, true, sync);
            let wi = l.ensure_work_item(p.id, 5, WorkItemKind::Issue).unwrap();
            l.outbox_ack(i64::MAX).unwrap();
            let mut s = snap(p.id, vec![]);
            s.prs = vec![mr(12, wi.id, PrState::Open)];
            let a = l.apply_github(&s).unwrap();
            assert_eq!(a.mirrored_prs, expected, "sync={sync}");
            let m = pr_mirrors(&l);
            assert_eq!(m.len(), expected);
            if sync {
                assert_eq!((m[0].gh_number, m[0].pr.number), (5, 12));
                assert_eq!(m[0].pr.state, PrState::Open);
                assert_eq!(m[0].pr.head_sha.as_deref(), Some("abc"));
                assert!(m[0].pr.url.ends_with("/-/merge_requests/12"));

                // Igual: nada novo; mesclado: entra de novo.
                l.outbox_ack(i64::MAX).unwrap();
                assert_eq!(l.apply_github(&s).unwrap().mirrored_prs, 0);
                s.prs = vec![mr(12, wi.id, PrState::Merged)];
                assert_eq!(l.apply_github(&s).unwrap().mirrored_prs, 1);
                assert_eq!(pr_mirrors(&l)[0].pr.state, PrState::Merged);
                // O espelho completo leva os MRs junto das issues.
                l.outbox_ack(i64::MAX).unwrap();
                assert_eq!(l.enqueue_issue_mirror(p.id).unwrap(), 1);
                assert_eq!(pr_mirrors(&l).len(), 1);
            }
        }
    }

    /// #134: o `pr_mirror` leva os checks e o review do MR, e entra de novo
    /// quando eles mudam sem o MR mudar.
    #[test]
    fn checks_e_review_do_mr_vao_no_pr_mirror() {
        use crate::{
            CheckSource, ChecksRead, PrCheck, PrChecksFetch, PrChecksSnapshot, PrReviews,
            ReviewThread,
        };
        let (l, p) = ledger_with_project();
        set_role(&l, p.id, true, true);
        let wi = l.ensure_work_item(p.id, 5, WorkItemKind::Issue).unwrap();
        let check = |c: &str| PrCheck {
            name: "test".into(),
            source: CheckSource::CheckRun,
            conclusion: Some(c.into()),
            url: None,
            job_id: Some(9),
        };
        let checks = |c: &str| PrChecksSnapshot {
            open: vec![12],
            updates: vec![PrChecksFetch {
                pr_number: 12,
                head: "P-5".into(),
                base: "develop".into(),
                head_sha: "abc".into(),
                runs: Some(ChecksRead {
                    checks: vec![check(c)],
                    etag: None,
                }),
                statuses: None,
            }],
        };
        let mut s = snap(p.id, vec![]);
        s.prs = vec![mr(12, wi.id, PrState::Open)];
        s.pr_checks = Some(checks("failure"));
        l.outbox_ack(i64::MAX).unwrap();
        l.apply_github(&s).unwrap();
        let m = pr_mirrors(&l);
        assert_eq!(m.len(), 1);
        let f = m[0].feedback.as_ref().unwrap();
        assert_eq!(f.checks.as_ref().unwrap().checks, vec![check("failure")]);
        assert_eq!(f.reviews_read_at, None);

        // Só os checks mudaram: o MR entra de novo, com os checks novos.
        l.outbox_ack(i64::MAX).unwrap();
        s.pr_checks = Some(checks("success"));
        assert_eq!(l.apply_github(&s).unwrap().mirrored_prs, 0);
        let m = pr_mirrors(&l);
        assert_eq!(m.len(), 1);
        let c = &m[0].feedback.as_ref().unwrap().checks;
        assert_eq!(c.as_ref().unwrap().checks, vec![check("success")]);

        // As discussões lidas também levam o MR ao outbox.
        l.outbox_ack(i64::MAX).unwrap();
        let thread = ReviewThread {
            id: "d1".into(),
            path: String::new(),
            line: None,
            outdated: false,
            author: "fulano".into(),
            author_association: "MEMBER".into(),
            external: false,
            body: "corrigir".into(),
            url: "u".into(),
            replies: 0,
            created_at: 5,
        };
        let r = PrReviews {
            number: 12,
            pr_updated_at: 1,
            threads: vec![thread.clone()],
            changes_requested: vec![],
        };
        assert_eq!(l.apply_pr_reviews(p.id, &[r]).unwrap(), 1);
        let m = pr_mirrors(&l);
        let f = m[0].feedback.as_ref().unwrap();
        assert_eq!(
            (f.reviews_read_at, f.threads.clone()),
            (Some(1), vec![thread])
        );

        // MR fora do `open` dos checks: os checks saem e o MR sobe sem eles.
        l.outbox_ack(i64::MAX).unwrap();
        s.pr_checks = Some(PrChecksSnapshot::default());
        l.apply_github(&s).unwrap();
        let m = pr_mirrors(&l);
        assert_eq!(m.len(), 1);
        assert!(m[0].feedback.as_ref().unwrap().checks.is_none());
    }

    #[test]
    fn status_leva_o_sync_state_e_a_prontidao() {
        let (l, p) = ledger_with_project();
        set_role(&l, p.id, true, true);
        l.apply_github(&snap(p.id, vec![])).unwrap();
        l.record_sync_error(p.id, "o Jira recusou a credencial (401)")
            .unwrap();
        l.outbox_ack(i64::MAX).unwrap();
        let r = TrackerReadiness {
            owner: "o".into(),
            checked_at: 7,
            ..TrackerReadiness::default()
        };
        assert!(l.enqueue_tracker_status(p.id, &r).unwrap());
        let out = l.outbox_pending(10).unwrap();
        let SyncChange::TrackerStatus(t) = &out[0].change else {
            panic!("{out:?}");
        };
        assert_eq!(t.last_ok_at, Some(100));
        assert_eq!(
            t.last_error.as_deref(),
            Some("o Jira recusou a credencial (401)")
        );
        assert!(t.last_attempt_at >= 100);
        assert_eq!(t.readiness, r);
    }
}
